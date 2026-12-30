// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Host-wide lanes. A Pool buys connected slots once, not a thread or a
//! queue per mount. Each direction of a slot carries exactly one packet per
//! use. There is no fd lookup in another process and no path-based member open.
use crate::worker_budget::{WorkerBudget, WorkerPermit};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::time::{Duration, Instant};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags,
    ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, Shutdown, shutdown};
pub use tidefs_linux_fsverity::host_buffer::Image;

mod projection;
pub use projection::{ProjectedRead, ReadBacking, ReadProjection, ReadWindow};
mod capacity;
pub use capacity::import_dirty_mib;
mod service;
mod barrier;
mod observation;
pub(crate) use observation::MemberReads;
pub(crate) use barrier::Barrier;
pub use service::serve;
pub(crate) use service::worker_directory;
#[cfg(test)]
pub(crate) use service::relocate_tests::fixture as relocation_test_host;
#[cfg(test)]
pub(crate) use service::prefix_refusal_fixture;

// HostExecutorWideAdmission: back the widest legal operation per port.
// A port never holds a second request or a second retained completion.
pub const MAX_IMAGE: usize = 512 * 1024;
// One outstanding record per import, inside the existing whole-plan
// bound. Only the single Rebalance port may transfer these larger images.
pub(crate) const MAX_RELOCATION: usize = 8 * 1024 * 1024;
// TIO5 READ-lane operation bit 7 fixes this independent wire bound.
pub(crate) const MAX_WIDE_READ_IMAGE: usize = 0x102000;
const MAX_WIDE_RECEIPT_FRAME: usize = 4096 + crate::RECORD_OVERHEAD_BYTES as usize;
pub(crate) const MAX_PORTS: usize = 8;
const REQUEST: usize = 40;
const REPLY: usize = 48;
// Full singleton selection and mirrored handoff must be understood
// before issue, not discovered after a selector has reached disk.
const MAGIC: [u8; 4] = *b"TIO5";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Lane {
    Read,
    Write,
    // Admitting independent dirty input cannot need an install credit.
    WriteInput,
    // One protected member barrier per Pool, never offered to body work.
    Barrier,
    Scrub,
    Trim,
    Rebalance,
}

const LANES: [Lane; 7] = [Lane::Read, Lane::Write, Lane::WriteInput, Lane::Barrier,
    Lane::Scrub, Lane::Trim, Lane::Rebalance];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Op {
    Prepare = 1,
    Read,
    Install,
    Sync,
    Window,
    Assemble,
    Relocate,
    WideRead = 8,
    Observe,
}

impl Lane {
    fn foreground_index(self) -> Option<usize> {
        match self { Self::Read => Some(0), Self::Write => Some(1), Self::WriteInput => Some(2), _ => None }
    }

    fn allows(self, op: Op) -> bool {
        matches!((self, op),
            (Self::Read | Self::Write | Self::Scrub | Self::Rebalance | Self::Trim | Self::Barrier, Op::Read)
            | (Self::Read, Op::Window | Op::Assemble | Op::WideRead)
            | (Self::WriteInput, Op::Prepare)
            | (Self::Write | Self::Scrub, Op::Install)
            | (Self::Rebalance, Op::Relocate)
            | (Self::Barrier, Op::Sync | Op::Observe)
            )
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn send(socket: BorrowedFd<'_>, packet: &[u8], rights: &[BorrowedFd<'_>], flags: SendFlags) -> io::Result<()> {
    send_slices(socket, &[IoSlice::new(packet)], packet.len(), rights, flags)
}

fn send_slices(socket: BorrowedFd<'_>, packet: &[IoSlice<'_>], length: usize,
    rights: &[BorrowedFd<'_>], flags: SendFlags) -> io::Result<()>
{
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !rights.is_empty() && !control.push(SendAncillaryMessage::ScmRights(rights)) {
        return Err(invalid("too many host I/O descriptors"));
    }
    let sent = loop {
        match sendmsg(socket, packet, &mut control, SendFlags::NOSIGNAL | flags) {
            Err(rustix::io::Errno::INTR) if flags.contains(SendFlags::DONTWAIT) => continue,
            result => break result?,
        }
    };
    if sent != length { return Err(invalid("short host I/O packet")); }
    Ok(())
}

fn receive(socket: BorrowedFd<'_>, packet: &mut [u8], flags: RecvFlags) -> io::Result<[Option<OwnedFd>; 4]> {
    let (length, files) = receive_packet(socket, packet, flags)?;
    if length != packet.len() { return Err(invalid("wrong host I/O packet length")); }
    Ok(files)
}

fn receive_packet(socket: BorrowedFd<'_>, packet: &mut [u8], flags: RecvFlags)
    -> io::Result<(usize, [Option<OwnedFd>; 4])>
{
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = loop {
        match recvmsg(socket, &mut [IoSliceMut::new(packet)], &mut control, RecvFlags::CMSG_CLOEXEC | flags) {
            Err(rustix::io::Errno::INTR) if flags.contains(RecvFlags::DONTWAIT) => continue,
            result => break result?,
        }
    };
    if got.bytes == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
    if got.flags.intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC) {
        return Err(invalid("truncated host I/O packet"));
    }
    let mut rights = control.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(files) => Some(files),
        _ => None,
    }).flatten();
    let files = std::array::from_fn(|_| rights.next());
    if rights.next().is_some() { return Err(invalid("extra host I/O descriptor")); }
    Ok((got.bytes, files))
}

#[derive(Debug)]
struct Port {
    socket: OwnedFd,
    busy: AtomicBool,
    next: AtomicU64,
    other: AtomicU64,
    members: AtomicU64,
}

#[derive(Debug)]
struct Import {
    // This is a separate shared flock on the exact claim, not the owner's
    // lock. SCM_RIGHTS retains the same open description through owner loss.
    fence: RwLock<Option<File>>,
    ports: [Vec<Port>; LANES.len()],
    provider: i32,
    lost: AtomicBool,
    parked: AtomicU64,
    read_results: AtomicU64,
    read_scratch: AtomicU64,
    wide_read: AtomicBool,
    retained_inputs: AtomicU64,
    transactions: crate::pool::transactions::Gate,
    budget: WorkerBudget,
    _capacity: Vec<File>,
}

// Use only before exposing a registration or at idle retirement, with
// admission excluded. Even a non-Barrier endpoint can fail separately.
fn endpoints_open(ports: &[Vec<Port>; LANES.len()]) -> io::Result<bool> {
    for port in ports.iter().flatten() {
        if !idle_endpoint_open(port)? { return Ok(false); }
    }
    Ok(true)
}

fn idle_endpoint_open(port: &Port) -> io::Result<bool> {
    let timeout = Timespec { tv_sec: 0, tv_nsec: 0 };
    // Nothing has been submitted on this sequence. A readable or failed
    // endpoint cannot back a new publication, even one that would decline.
    let mut probe = [PollFd::new(&port.socket, PollFlags::IN)];
    loop {
        match poll(&mut probe, Some(&timeout)) {
            Ok(n) => return Ok(n == 0),
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

impl Import {
    // The caller holds fence.write(), excluding all sends and new grants.
    // Shutdown is a wakeup, not a drain acknowledgement. Keep the claim
    // and all per-request custody on an uncertain path.
    fn revoke_ports(&self) {
        if !self.lost.swap(true, Ordering::AcqRel) {
            for port in self.ports.iter().flatten() {
                let _ = shutdown(&port.socket, Shutdown::Both);
            }
        }
    }
}

/// One registration for the lifetime of a live Pool import. Child mounts
/// and block exports clone the handle, never the registration or its caps.
#[derive(Clone, Debug)]
pub struct HostIo(Arc<Import>);

/// A Pool can remember an outstanding member transfer without owning
/// the registration or retaining the import fence after export.
#[derive(Debug)]
pub(crate) struct ImportKey(std::sync::Weak<Import>);

impl HostIo {
    /// A readiness hint never consumes the terminal reply. Also observe
    /// registration HUP without reading the protected liveness socket.
    pub fn wait_event(&self, ready: Option<BorrowedFd<'_>>, deadline: Instant) -> io::Result<()> {
        let closed = || io::Error::from(io::ErrorKind::NotConnected);
        loop {
            let live = self.liveness().ok_or_else(closed)?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            let bound = if ready.is_none() { left.min(Duration::from_millis(1)) } else { left };
            let timeout = Timespec { tv_sec: bound.as_secs() as _, tv_nsec: bound.subsec_nanos() as _ };
            let mut fds = [PollFd::new(&live, PollFlags::empty()), PollFd::new(&live, PollFlags::empty())];
            if let Some(ref fd) = ready { fds[1] = PollFd::new(fd, PollFlags::IN); }
            match poll(&mut fds, Some(&timeout)) {
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
                Ok(_) if self.lost() || !fds[0].revents().is_empty() => {
                    self.disconnect();
                    return Err(closed());
                }
                Ok(0) if ready.is_some() => continue,
                Ok(_) => return Ok(()),
            }
        }
    }
}

impl HostIo {
    /// A returned frame must not activate a private executor or new budget.
    pub(crate) fn execution_budget(&self) -> &WorkerBudget { &self.0.budget }

    /// Primitive policy inputs: ordinary Pool debits and posted READ,
    /// WRITE and WRITE_INPUT work; counts are pressure deferrals, cold
    /// multi-window dispatches and warm multi-window dispatches.
    pub fn primitive_pressure_status(&self) -> Option<(usize, [usize; 3], [u64; 3])> {
        let budget = &self.0.budget;
        Some((budget.ordinary_workers(), budget.posted_foreground(), budget.primitive_pressure_counters()?))
    }

    pub(crate) fn import_key(&self) -> ImportKey { ImportKey(Arc::downgrade(&self.0)) }
    pub(crate) fn matches_import(&self, key: &ImportKey) -> bool {
        std::ptr::eq(key.0.as_ptr(), Arc::as_ptr(&self.0))
    }
}

/// Dirty bytes already paid for by write admission. Only a bounded subset
/// retains its original descriptor to serve independent read-after-write.
/// The dirty allocation and each in-flight projection share its lifetime.
pub struct RetainedInput {
    image: Image,
    nonzero: bool,
    host: HostIo,
}

impl RetainedInput {
    pub fn nonzero(&self) -> bool { self.nonzero }
    pub fn image(&self) -> &Image { &self.image }
}

impl std::ops::Deref for RetainedInput {
    type Target = [u8];
    fn deref(&self) -> &[u8] { &self.image }
}

impl Drop for RetainedInput {
    fn drop(&mut self) { self.host.0.retained_inputs.fetch_sub(1, Ordering::Release); }
}

/// The same checked request when the owner cannot retain another fd.
/// No range constructor: the witness describes the whole immutable input.
pub struct MappedInput {
    bytes: tidefs_linux_fsverity::host_buffer::Mapping,
    nonzero: bool,
}

impl MappedInput {
    pub fn nonzero(&self) -> bool { self.nonzero }
}

impl std::ops::Deref for MappedInput {
    type Target = [u8];
    fn deref(&self) -> &[u8] { &self.bytes }
}

/// A non-cloneable slot. Dropping before transfer returns it. Dropping after
/// transfer without a terminal record shuts down this import's submission.
pub struct Offer {
    host: HostIo,
    lane: Lane,
    index: usize,
    sequence: u64,
    posted: bool,
    _extra: Option<WorkerPermit>,
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Offer").field("lane", &self.lane).field("slot", &self.index)
            .field("sequence", &self.sequence).field("posted", &self.posted).finish()
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        if self.posted {
            self.host.disconnect();
            // Lost work is no longer a local demand sample; this does
            // not release the provider's debit or the original claim.
            self.settle_foreground();
        } else {
            self.port().busy.store(false, Ordering::Release);
        }
    }
}

impl HostIo {
    /// Return the original claim only for a complete pre-lend refusal.
    pub(crate) fn join(fence: File, cap: Option<u8>, budget: WorkerBudget)
        -> io::Result<std::ops::ControlFlow<File, Self>>
    {
        let count = budget.limit(usize::from(cap.unwrap_or(4))).clamp(1, MAX_PORTS);
        let Some((provider, ports, capacity)) = service::register(count)? else {
            return Ok(std::ops::ControlFlow::Break(fence));
        };
        Ok(std::ops::ControlFlow::Continue(Self::from_registration(fence, provider, ports, budget, capacity)))
    }

    fn from_registration(fence: File, provider: i32, ports: [Vec<Port>; LANES.len()], budget: WorkerBudget, capacity: Vec<File>) -> Self {
        Self(Arc::new(Import {
            fence: RwLock::new(Some(fence)), provider, ports, lost: AtomicBool::new(false),
            parked: AtomicU64::new(0), read_results: AtomicU64::new(0),
            read_scratch: AtomicU64::new(0), wide_read: AtomicBool::new(false),
            retained_inputs: AtomicU64::new(0), transactions: Default::default(), budget, _capacity: capacity,
        }))
    }

    /// The Pool gate lives exactly as long as this registration. A clone
    /// for a sibling dataset or another frontend cannot create a new gate.
    pub fn transactions(&self) -> crate::pool::transactions::Transactions<'_> {
        crate::pool::transactions::Transactions::for_import(self)
    }

    pub(crate) fn gate(&self) -> &crate::pool::transactions::Gate { &self.0.transactions }
    pub(crate) fn same_import(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
    pub(crate) fn write_capacity(&self) -> u64 { self.0.ports[Lane::Write as usize].len() as u64 }
    pub(crate) fn hold_registration(&self) -> Option<impl Drop + '_> {
        let open = self.0.fence.try_read().ok()?;
        if self.lost() || open.is_none() { return None; }
        Some(open)
    }

    /// PID from SO_PEERCRED at registration. This is diagnostic only:
    /// the connected port, not this number, establishes custody.
    pub fn provider_pid(&self) -> i32 { self.0.provider }

    /// Derive observations on demand from the exact per-port sequence
    /// counters. No shared metrics write or allocation on the request path.
    /// Terminal counts include member errors and do not imply durability.
    pub fn activity(&self) -> impl Iterator<Item = (&'static str, usize, usize, u64)> + '_ {
        LANES.into_iter().map(|lane| {
            let name = match lane {
                Lane::Read => "read", Lane::Write => "write", Lane::WriteInput => "write_input",
                Lane::Barrier => "barrier", Lane::Scrub => "scrub", Lane::Trim => "trim",
                Lane::Rebalance => "rebalance",
            };
            let ports = &self.0.ports[lane as usize];
            let held = ports.iter().filter(|port| port.busy.load(Ordering::Acquire)).count();
            let terminal = ports.iter().fold(0u64, |total, port| {
                total.saturating_add(port.next.load(Ordering::Relaxed) - 1)
            });
            (name, ports.len(), held, terminal)
        })
    }

    /// Sample monotonically increasing, disjoint counters. Subtracting
    /// windows from a separately sampled total would misclassify in-flight
    /// updates as member traffic. Each port has only one active collector.
    pub fn read_terminals(&self) -> (u64, u64) {
        self.transfer_terminals(Lane::Read)
    }

    /// Separate prerequisite capture from the install that it enables.
    pub fn write_terminals(&self) -> (u64, u64) {
        self.transfer_terminals(Lane::Write)
    }

    fn transfer_terminals(&self, lane: Lane) -> (u64, u64) {
        self.0.ports[lane as usize].iter().fold((0u64, 0u64), |(reads, rest), port| {
            (reads.saturating_add(port.members.load(Ordering::Relaxed)),
             rest.saturating_add(port.other.load(Ordering::Relaxed)))
        })
    }

    pub fn lost(&self) -> bool { self.0.lost.load(Ordering::Acquire) }

    /// The one protected port lives as long as this registration. All
    /// sessions may listen for HUP; only its actual offer can read a reply.
    pub fn liveness(&self) -> Option<BorrowedFd<'_>> {
        (!self.lost()).then(|| self.0.ports[Lane::Barrier as usize][0].socket.as_fd())
    }

    /// A disconnected service cannot prove an operation terminal. Do not
    /// attach a replacement provider or release the original import claim.
    pub fn disconnect(&self) {
        if self.lost() { return; }
        let _closing = self.0.fence.write().unwrap();
        self.0.revoke_ports();
    }

    /// Only after every carrier has joined and the Pool has closed. Leave
    /// the claim locked on failure. Export needs its own exclusive flock.
    pub fn retire(&self) -> io::Result<()> {
        // Don't take the registration write lock from an existing flight.
        // A continuation must not mistake a failed drain probe for loss.
        // Keep admission exclusive across both samples: new file
        // assemblies, cuts and edits must not enter this gap.
        let _idle = self.gate().try_retire().ok_or(io::ErrorKind::WouldBlock)?;
        if !self.transfers_idle() { return Err(io::ErrorKind::WouldBlock.into()); }
        let mut fence = self.0.fence.try_write().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
            std::sync::TryLockError::Poisoned(_) => io::Error::other("host I/O claim poisoned"),
        })?;
        if self.lost() { return Err(io::Error::other("lost host I/O custody")); }
        if !self.transfers_idle() { return Err(io::ErrorKind::WouldBlock.into()); }
        let open = endpoints_open(&self.0.ports);
        self.0.revoke_ports();
        if !open? {
            return Err(io::Error::other("host I/O did not drain before export"));
        }
        fence.take();
        Ok(())
    }

    fn transfers_idle(&self) -> bool {
        self.0.parked.load(Ordering::Acquire) == 0
            && self.0.read_results.load(Ordering::Acquire) == 0
            && self.0.read_scratch.load(Ordering::Acquire) == 0
            && !self.0.ports.iter().flatten().any(|port| port.busy.load(Ordering::Acquire))
    }

    pub fn retain_input(&self, prepared: PreparedInput) -> Result<RetainedInput, MappedInput> {
        let PreparedInput { image, nonzero, .. } = prepared;
        let mapped = |image: Image| MappedInput { bytes: image.into_mapping(), nonzero };
        let Ok(_open) = self.0.fence.try_read() else { return Err(mapped(image)); };
        if self.lost() { return Err(mapped(image)); }
        const MAX_OPEN_INPUTS: u64 = 128;
        match self.0.retained_inputs.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_OPEN_INPUTS).then_some(n + 1)
        }) {
            Ok(_) => Ok(RetainedInput { image, nonzero, host: self.clone() }),
            Err(_) => Err(mapped(image)),
        }
    }

    /// One processing and two additional images per input port. Prepay
    /// all three states (waiting, posted, prepared) against this same
    /// Pool ceiling. Reordering cannot keep a terminal provider slot busy.
    fn input_limit(&self) -> u64 { 3 * self.0.ports[Lane::WriteInput as usize].len() as u64 }

    pub fn ingress_available(&self) -> bool {
        !self.lost() && self.0.parked.load(Ordering::Acquire) < self.input_limit()
    }

    pub fn park_image(&self) -> Option<ParkedImage> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() { return None; }
        self.0.parked.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < self.input_limit()).then_some(n + 1)
        }).ok()?;
        Some(ParkedImage(self.clone()))
    }

    /// Temporary memory is not cache residency. Allow one fragmented 1 MiB
    /// read (at most one 16-byte interval per byte) and a bounded assembly,
    /// plan and decode allowance per registered port, across all mounts.
    /// The caller debits actual bytes, not this maximum, before allocation.
    pub fn reserve_read_scratch(&self, bytes: u64) -> Option<ReadScratch> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() || bytes == 0 { return None; }
        let ports = self.0.ports[Lane::Read as usize].len() as u64;
        let limit = (16 + 4 * ports) << 20;
        self.0.read_scratch.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            n.checked_add(bytes).filter(|sum| *sum <= limit)
        }).ok()?;
        Some(ReadScratch { host: self.clone(), bytes })
    }

    /// One maximum-size verified result per credit. A terminal frame can
    /// leave its port while joiners still hold it. Account for these
    /// separately from the image currently being filled by the provider.
    pub fn reserve_read_result(&self) -> Option<ReadResultSpace> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() { return None; }
        let limit = 2 * self.0.ports[Lane::Read as usize].len() as u64;
        self.0.read_results.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < limit).then_some(n + 1)
        }).ok()?;
        Some(ReadResultSpace(self.clone()))
    }

    /// One wide flight per import, pricing both full images if mirrored.
    /// A returned mapping can outlive its port; custody follows the bytes.
    pub(crate) fn reserve_wide_read(&self, returning: &ReadResultSpace) -> Option<WideReadSpace> {
        if !Arc::ptr_eq(&self.0, &returning.0.0) { return None; }
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() || self.0.wide_read.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return None;
        }
        Some(WideReadSpace(Arc::new(WideReadDebit(self.clone()))))
    }


    pub fn reserve(&self, lane: Lane) -> io::Result<Option<Offer>> {
        if self.lost() { return Err(io::Error::other("lost host I/O custody")); }
        let Ok(open) = self.0.fence.try_read() else { return Ok(None); };
        if self.lost() { return Err(io::Error::other("lost host I/O custody")); }
        for (index, port) in self.0.ports[lane as usize].iter().enumerate() {
            if port.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
                continue;
            }
            let sequence = port.next.load(Ordering::Relaxed);
            if sequence == u64::MAX {
                port.busy.store(false, Ordering::Release);
                drop(open);
                self.disconnect();
                return Err(io::Error::other("host I/O registration expired"));
            }
            // The first port is the lane's Pool reservation. Additional
            // ports share Pool headroom with other work through collection.
            // Node debit belongs to the provider, not to this socket.
            let extra = if index == 0 { None } else {
                let Some(permit) = self.0.budget.try_reserve_port() else {
                    port.busy.store(false, Ordering::Release);
                    return Ok(None);
                };
                Some(permit)
            };
            return Ok(Some(Offer { host: self.clone(), lane, index, sequence, posted: false, _extra: extra }));
        }
        Ok(None)
    }
}

/// Import-scoped debit. Must not be retained in any resident cache.
#[must_use]
pub struct ReadScratch {
    host: HostIo,
    bytes: u64,
}

impl Drop for ReadScratch {
    fn drop(&mut self) { self.host.0.read_scratch.fetch_sub(self.bytes, Ordering::Release); }
}

#[must_use]
pub struct ReadResultSpace(HostIo);

impl Drop for ReadResultSpace {
    fn drop(&mut self) { self.0.0.read_results.fetch_sub(1, Ordering::Release); }
}

#[derive(Debug)]
pub struct ParkedImage(HostIo);

impl Drop for ParkedImage {
    fn drop(&mut self) { self.0.0.parked.fetch_sub(1, Ordering::Release); }
}

// A wide result can lend its sealed mapping to a bounded WINDOW. The
// regular return path does not allocate or share this additional debit.
#[derive(Clone, Debug)]
pub(crate) struct WideReadSpace(Arc<WideReadDebit>);

impl WideReadSpace {
    fn belongs_to(&self, host: &HostIo) -> bool { Arc::ptr_eq(&host.0, &self.0.0.0) }
}

#[derive(Debug)]
struct WideReadDebit(HostIo);

impl Drop for WideReadDebit {
    fn drop(&mut self) { self.0.0.wide_read.store(false, Ordering::Release); }
}

/// One exact leg. The output descriptor and verification wakeup must
/// exist before the first send, including on a mirrored placement.
#[derive(Debug)]
struct ReadLeg {
    op: Op,
    ranges: [(u64, usize); 2],
    output: File,
    verification: Option<crate::primitives::VerifySeat>,
}

impl ReadLeg {
    fn prepare(offer: &Offer, ranges: [(u64, usize); 2], wide: Option<&WideReadSpace>) -> io::Result<Self> {
        let op = if ranges[0].1.saturating_add(ranges[1].1) <= MAX_IMAGE {
            Op::Read
        } else if wide.is_some_and(|space| space.belongs_to(&offer.host)) {
            Op::WideRead
        } else { return Err(invalid("wide READ has no debit from its issuing import")); };
        let length = operation_length(offer.lane, op, ranges)?;
        if !matches!(offer.lane, Lane::Read | Lane::Write) || !offer.lane.allows(op) || length == 0 {
            return Err(invalid("unfunded foreground read"));
        }
        Ok(Self { op, ranges, output: Image::empty()?, verification: offer.host.execution_budget().prepare_verify(length)? })
    }

    fn send(self, offer: Offer, member: &File, wide: Option<&WideReadSpace>) -> io::Result<Pending> {
        if self.op == Op::WideRead && !wide.is_some_and(|space| space.belongs_to(&offer.host)) {
            return Err(invalid("missing wide READ continuation"));
        }
        let mut pending = offer.post(self.op, Some(member), self.ranges, None, Some(self.output), None)?;
        pending.verification = self.verification;
        pending._wide = wide.cloned();
        Ok(pending)
    }
}

/// A submitted operation retains its completion charge. The caller owns
/// the corresponding physical pin and the exact expected view separately.
#[derive(Debug)]
#[must_use = "collect or fence the exact operation before reusing a member range"]
pub struct Pending {
    // Drop a retained observation before Offer makes its port available.
    // For an in-flight input the provider holds its own sealed descriptor.
    image: Option<Image>,
    offer: Offer,
    op: Op,
    length: usize,
    output: Option<File>,
    terminal: bool,
    successful: bool,
    refused_prefix: bool,
    mate: Option<ReadLeg>,
    verification: Option<crate::primitives::VerifySeat>,
    _wide: Option<WideReadSpace>,
}

/// Terminal frame custody. There is deliberately no poll or generic
/// resubmission operation on this type. Only a paid primary may use the
/// same port to corroborate a replica. The last leg can return its port
/// before CPU work if the sealed image has its own return debit.
pub(crate) enum ReturnedRead {
    Mate(Pending),
    Port(Pending),
    Funded { debit: ReadResultSpace, _wide: Option<WideReadSpace>, verification: Option<crate::primitives::VerifySeat> },
}

impl ReturnedRead {
    pub(crate) fn issuing_host(&self) -> &HostIo {
        match self {
            Self::Mate(pending) | Self::Port(pending) => pending.issuing_host(),
            Self::Funded { debit, .. } => &debit.0,
        }
    }

    pub(crate) fn take_verification(&mut self) -> Option<crate::primitives::VerifySeat> {
        match self {
            Self::Mate(pending) | Self::Port(pending) => pending.verification.take(),
            Self::Funded { verification, .. } => verification.take(),
        }
    }

    pub(crate) fn into_mate(self) -> Option<Pending> {
        match self { Self::Mate(pending) => Some(pending), _ => None }
    }

    pub(crate) fn release(self, slot: &mut Option<ReadResultSpace>) {
        if let Self::Funded { debit, .. } = self {
            debug_assert!(slot.is_none());
            *slot = Some(debit);
        }
    }
}

impl Pending {
    pub(crate) fn returned(mut self, needs_mate: bool, slot: &mut Option<ReadResultSpace>)
        -> io::Result<ReturnedRead>
    {
        if !self.terminal || !self.successful || self.output.is_some() || self.offer.posted
            || !matches!(self.op, Op::Read | Op::WideRead) || !matches!(self.offer.lane, Lane::Read | Lane::Write)
            || self.offer.host.lost() || slot.as_ref().is_some_and(|s| !self.offer.host.same_import(&s.0))
        { return Err(invalid("no matching terminal read for verification")); }
        if needs_mate != self.mate.is_some() { return Err(invalid("read changed its mirror duty")); }
        if needs_mate { return Ok(ReturnedRead::Mate(self)); }
        let Some(debit) = slot.take().or_else(|| self.offer.host.reserve_read_result()) else {
            return Ok(ReturnedRead::Port(self));
        };
        Ok(ReturnedRead::Funded { debit, _wide: self._wide.take(), verification: self.verification.take() })
    }
}

/// Facts about an immutable input, not a receipt or a durability decision.
#[derive(Debug)]
pub struct PreparedInput {
    image: Image,
    digest: [u8; 32],
    nonzero: bool,
}

impl PreparedInput {
    pub fn digest(&self) -> [u8; 32] { self.digest }
    pub fn into_image(self) -> Image { self.image }
}

#[derive(Debug)]
pub enum Completion {
    Prepared(PreparedInput),
    Read(Image),
    Done,
}

#[cfg(test)]
type TestPeers = [Option<OwnedFd>; LANES.len()];

// A waiter on any lane observes the registration's barrier socket too.
// Keep the other peers live until the last consumer releases this import.
#[cfg(test)]
fn endpoints() -> (HostIo, TestPeers) {
    use rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};
    let mut peers = std::array::from_fn(|_| None);
    let ports = std::array::from_fn(|i| {
        let (socket, peer) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None).unwrap();
        peers[i] = Some(peer);
        vec![Port { socket, busy: AtomicBool::new(false), next: AtomicU64::new(1),
            other: AtomicU64::new(0), members: AtomicU64::new(0) }]
    });
    (HostIo::from_registration(Image::empty().unwrap(), 0, ports, WorkerBudget::new(Some(0)), Vec::new()), peers)
}

#[cfg(test)]
mod retire_tests {
    use super::*;

    #[test]
    fn edits_exclude_new_cuts_without_excluding_each_other_or_completion() {
        let (host, _peers) = endpoints();
        let install = host.transactions().begin_install(crate::pool::transactions::Placement::Independent).unwrap();
        let sibling = host.clone();
        let a = host.transactions().try_buffered_edit().unwrap();
        let b = sibling.transactions().try_buffered_edit().unwrap();
        assert!(host.transactions().installing());
        assert!(host.transactions().cut_over_file().is_none());
        drop(install);
        assert!(!host.transactions().installing());
        assert!(host.transactions().try_checkpoint().is_none());
        drop(a);
        assert!(host.transactions().begin_install(crate::pool::transactions::Placement::Independent).is_none());
        drop(b);

        let turn = host.transactions().try_checkpoint().unwrap();
        let work = turn.claim_checkpoint().unwrap();
        let edit = host.transactions().try_buffered_edit().unwrap();
        assert!(host.transactions().checkpoint_active());
        assert!(work.current());
        assert!(host.transactions().begin_install(crate::pool::transactions::Placement::Follower).is_none());
        drop(turn);
        drop(work);
        assert!(!host.transactions().checkpoint_active());
        assert!(sibling.transactions().try_checkpoint().is_none());
        drop(edit);
        assert!(sibling.transactions().try_checkpoint().is_some());
        host.retire().unwrap();
        assert!(sibling.transactions().try_buffered_edit().is_none());
    }

    #[test]
    fn refill_cannot_start_after_edit_preflight_or_lose_its_wake() {
        let (host, _peers) = endpoints();
        let _watch = host.transactions().watch_refills(Arc::default()).unwrap();
        let edit = host.transactions().try_buffered_edit().unwrap();
        host.transactions().request_refill();
        assert!(host.transactions().try_refill().is_none());
        assert!(host.transactions().refill_notified());
        drop(edit);
        let cut = host.transactions().try_refill().unwrap();
        assert!(host.transactions().refill_notified());
        drop(cut);
        assert!(host.transactions().refill_notified());
        let cut = host.transactions().try_refill().unwrap();
        cut.acknowledge_refill();
        assert!(!host.transactions().refill_notified());
        drop(cut);
        host.retire().unwrap();
    }

    #[test]
    fn retiring_with_an_active_edit_preserves_the_claim() {
        let (host, _peers) = endpoints();
        let edit = host.transactions().try_buffered_edit().unwrap();
        assert_eq!(host.retire().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(!host.lost());
        assert!(host.0.fence.read().unwrap().is_some());
        drop(edit);
        host.retire().unwrap();
        assert!(host.transactions().try_buffered_edit().is_none());
    }

    #[test]
    fn only_a_granted_drain_defers_refill_and_it_cannot_post() {
        let (host, _peers) = endpoints();
        let tx = host.transactions();
        let cut = tx.try_maintenance().unwrap();
        assert!(cut.claim_checkpoint().is_none());
        assert!(tx.try_carrier_drain().is_none());
        drop(cut);
        let _watch = tx.watch_refills(Arc::default()).unwrap();
        tx.request_refill();
        let mut assembly = tx.reserve_file_assembly().unwrap();
        assembly.request_forced_commit();
        assert!(tx.try_carrier_drain().is_none());
        assert!(tx.refill_requested());
        drop(assembly.await_forced_commit().unwrap());
        let drain = tx.try_carrier_drain().unwrap();
        assert!(drain.current(&host));
        assert!(tx.refill_notified() && !tx.refill_requested());
        assert!(tx.try_refill().is_none());
        assert!(tx.try_maintenance().is_none());
        assert!(tx.try_checkpoint().is_none());
        assert!(tx.try_buffered_edit().is_none());
        drop(drain);
        assert!(tx.try_refill().is_some());
    }

    #[test]
    fn assembly_cannot_cross_the_retirement_admission_sample() {
        let (host, _peers) = endpoints();
        let idle = host.gate().try_retire().unwrap();
        assert!(host.transactions().reserve_file_assembly().is_none());
        drop(idle);
        let assembly = host.transactions().reserve_file_assembly().unwrap();
        assert_eq!(host.retire().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(!host.lost());
        drop(assembly);
        host.retire().unwrap();
    }

    #[test]
    fn preflight_excludes_starts_without_opening_a_publisher() {
        use crate::pool::transactions::Placement;
        let (host, _peers) = endpoints();
        let (other, _other_peers) = endpoints();
        let tx = host.transactions();
        let edit = tx.try_guarded_edit().unwrap();
        assert!(edit.current(&host) && !edit.current(&other));
        assert!(tx.exclusive_active() && !tx.checkpoint_active());
        assert!(tx.try_checkpoint().is_none() && tx.try_buffered_edit().is_none());
        assert!(tx.begin_install(Placement::Independent).is_none());
        assert!(tx.begin_install(Placement::Follower).is_none());
        assert!(tx.try_maintenance().is_none() && tx.try_carrier_drain().is_none());
        assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        assert!(edit.into_checkpoint(&other).is_none());
        assert!(!tx.quiescing());
        let edit = tx.try_guarded_edit().unwrap();
        let turn = edit.into_checkpoint(&host).unwrap();
        assert!(tx.checkpoint_active() && turn.guarded_publication_current());
        assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        assert!(tx.try_guarded_edit().is_none());
        drop(turn);
        assert!(!tx.exclusive_active());
        let edit = tx.try_guarded_edit().unwrap();
        host.disconnect();
        assert!(edit.into_checkpoint(&host).is_none());
        assert!(!tx.exclusive_active());
    }

    #[test]
    fn busy_barrier_cannot_admit_publication_and_does_not_hold_the_drain() {
        let (host, _peers) = endpoints();
        let tx = host.transactions();
        let held = host.reserve(Lane::Barrier).unwrap().unwrap();
        assert!(tx.try_checkpoint().is_none());
        assert!(tx.try_guarded_edit().is_none());
        assert!(!tx.exclusive_active());
        assert!(!host.lost());

        let mut assembly = tx.reserve_file_assembly().unwrap();
        assembly.request_forced_commit();
        assert!(assembly.await_forced_commit().is_none());
        assert!(tx.commit_requested(), "a refused port must not lose a close obligation");
        assert!(tx.try_carrier_drain().is_none());
        drop(assembly);

        let drain = tx.try_carrier_drain().unwrap();
        assert!(drain.current(&host));
        drop(drain);
        assert_eq!(host.retire().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(held);
        let turn = tx.try_checkpoint().unwrap();
        assert!(turn.publication_host().is_some());
        assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        drop(turn);
        host.retire().unwrap();
    }

    #[test]
    fn closed_idle_barrier_cannot_admit_guarded_work() {
        let (host, mut peers) = endpoints();
        drop(peers[Lane::Barrier as usize].take());
        assert!(!host.lost());
        assert!(host.transactions().try_checkpoint().is_none());
        assert!(!host.transactions().checkpoint_active());
        assert!(host.lost());
        assert!(host.transactions().try_carrier_drain().is_none());
        assert!(host.0.fence.read().unwrap().is_some());
    }

    #[test]
    fn provider_loss_after_cut_is_not_a_guarded_decline() {
        let (host, mut peers) = endpoints();
        let turn = host.transactions().try_checkpoint().unwrap();
        assert!(turn.guarded_publication_current());
        drop(peers[Lane::Barrier as usize].take());
        assert!(!turn.guarded_publication_current());
        assert!(host.lost());
        drop(turn);
        assert!(!host.transactions().checkpoint_active());
    }

    #[test]
    fn idle_endpoint_loss_is_not_clean_retirement() {
        for lane in LANES {
            let (host, mut peers) = endpoints();
            drop(peers[lane as usize].take());
            // No FUSE session or pending poll has consumed the hangup.
            assert!(!host.lost());
            assert!(host.retire().is_err(), "dead {lane:?} endpoint was accepted");
            assert!(host.lost());
            assert!(host.0.fence.read().unwrap().is_some());
        }
    }

    #[test]
    fn live_idle_registration_retires_without_consuming_a_status() {
        let (host, _peers) = endpoints();
        host.retire().unwrap();
        assert!(host.0.fence.read().unwrap().is_none());
    }

    #[test]
    fn unsolicited_status_does_not_make_an_idle_port_terminal() {
        let (host, peers) = endpoints();
        let peer = peers[Lane::Write as usize].as_ref().unwrap();
        send(peer.as_fd(), &[0; REPLY], &[], SendFlags::DONTWAIT).unwrap();
        assert!(host.retire().is_err());
        assert_eq!(host.0.ports[Lane::Write as usize][0].next.load(Ordering::Acquire), 1);
        assert!(host.0.fence.read().unwrap().is_some());
    }
}

fn checked_length(ranges: [(u64, usize); 2], limit: usize) -> io::Result<usize> {
    let mut total = 0usize;
    for (offset, len) in ranges {
        if len > limit - total || offset > i64::MAX as u64 - len as u64 || len == 0 && offset != 0 {
            return Err(invalid("range outside host I/O reservation"));
        }
        total += len;
    }
    Ok(total)
}

pub(crate) const RELOCATE_METADATA: usize = 224;
const RELOCATE_PAYLOAD_AT: usize = 96;

fn operation_length(lane: Lane, op: Op, ranges: [(u64, usize); 2]) -> io::Result<usize> {
    if ranges[0].1 == 0 || matches!(op, Op::Prepare | Op::Assemble | Op::Observe) && ranges[0].0 != 0 {
        return Err(invalid("missing primary host I/O range"));
    }
    if lane == Lane::Rebalance && op == Op::Read {
        if ranges[1] != (0, 0) { return Err(invalid("relocation needs one indexed frame")); }
        return checked_length(ranges, MAX_RELOCATION);
    }
    if op == Op::Relocate {
        let (_, total) = ranges[0];
        let (start, body) = ranges[1];
        if start != RELOCATE_PAYLOAD_AT as u64 || body == 0
            || body.checked_add(RELOCATE_METADATA) != Some(total)
        { return Err(invalid("invalid relocation frame ranges")); }
        if lane != Lane::Rebalance { return Err(invalid("relocation outside Rebalance")); }
        return checked_length([ranges[0], (0, 0)], MAX_RELOCATION);
    }
    if op == Op::WideRead {
        let length = checked_length(ranges, MAX_WIDE_READ_IMAGE)?;
        if length <= MAX_IMAGE || !(1..=MAX_WIDE_RECEIPT_FRAME).contains(&ranges[1].1) {
            return Err(invalid("invalid wide framed READ size"));
        }
        return Ok(length);
    }
    if op == Op::Assemble {
        if lane != Lane::Read || ranges[1] != (0, 0) { return Err(invalid("invalid sparse READ")); }
        return checked_length(ranges, projection::MAX_ASSEMBLY);
    }
    if op == Op::Observe && lane != Lane::Barrier {
        return Err(invalid("observations require the reserved barrier port"));
    }
    if op != Op::Sync {
        if op != Op::Read && ranges[1] != (0, 0) {
            return Err(invalid("unexpected second host I/O range"));
        }
        return checked_length(ranges, MAX_IMAGE);
    }
    // A selector port reserves its own small plan; the prior image is
    // transferred from the completed WRITE, never copied into this plan.
    if ranges[0].0 != 0 || ranges[0].1 > barrier::LIMIT { return Err(invalid("oversize barrier")); }
    checked_length([ranges[1], (0, 0)], MAX_IMAGE)?;
    Ok(ranges[0].1)
}

impl Offer {
    fn settle_foreground(&self) {
        if let Some(lane) = self.lane.foreground_index() { self.host.0.budget.host_foreground_settled(lane); }
    }

    fn port(&self) -> &Port { &self.host.0.ports[self.lane as usize][self.index] }

    pub(crate) fn reserved_by(&self, host: &HostIo) -> bool {
        !self.posted && self.lane == Lane::Barrier && self.host.same_import(host)
    }

    pub(crate) fn check_idle_barrier(&self) -> bool {
        if self.lane != Lane::Barrier || self.posted || self.host.lost() { return false; }
        if !matches!(idle_endpoint_open(self.port()), Ok(true)) {
            self.host.disconnect();
            return false;
        }
        !self.host.lost()
    }

    pub fn prepare(self, bytes: &[u8]) -> io::Result<Pending> {
        if !(1..=MAX_IMAGE).contains(&bytes.len()) { return Err(invalid("invalid preparation size")); }
        self.prepare_image(Image::copy_from(bytes)?)
    }

    pub fn prepare_image(self, image: Image) -> io::Result<Pending> {
        self.post(Op::Prepare, None, [(0, image.len()), (0, 0)], Some(image), None, None)
    }

    pub(crate) fn read(self, member: &File, ranges: [(u64, usize); 2]) -> io::Result<Pending> {
        if matches!(self.lane, Lane::Read | Lane::Write) {
            return self.read_framed(member, ranges, None, None);
        }
        self.post(Op::Read, Some(member), ranges, None, Some(Image::empty()?), None)
    }

    pub(crate) fn read_framed(self, member: &File, ranges: [(u64, usize); 2], wide: Option<&WideReadSpace>,
        mate: Option<[(u64, usize); 2]>) -> io::Result<Pending>
    {
        if mate.is_some() && self.sequence >= u64::MAX - 1 { return Err(invalid("mirror sequence exhausted")); }
        let first = ReadLeg::prepare(&self, ranges, wide)?;
        let mate = mate.map(|other| ReadLeg::prepare(&self, other, wide)).transpose()?;
        let mut pending = first.send(self, member, wide)?;
        pending.mate = mate;
        Ok(pending)
    }

    /// Read a previously admitted immutable cache or overlay interval. The
    /// worker makes the one reply copy, never another member read or an
    /// expansion to the surrounding frame. The owner retains the original
    /// evidence until collection; a returned image alone proves no identity.
    fn window(self, source: &Image, offset: usize, len: usize) -> io::Result<Pending> {
        if !(1..=MAX_IMAGE).contains(&len) || !offset.checked_add(len).is_some_and(|end| end <= source.len()) {
            return Err(invalid("cache projection outside captured interval"));
        }
        self.post(Op::Window, Some(source.file()), [(offset as u64, len), (0, 0)], None,
            Some(Image::empty()?), None)
    }

    /// One pre-funded logical reply, not a second cache or member fill.
    /// Capture just the resident pieces at their final offsets. The READ
    /// worker may finish the zero tail and seal the length; no descriptor
    /// can change the captured bytes or shorten the original projection.
    fn assemble<'a>(self, len: usize, pieces: impl IntoIterator<Item = (usize, &'a [u8])>) -> io::Result<Pending> {
        use rustix::fs::{fcntl_add_seals, SealFlags};
        use std::os::unix::fs::FileExt;
        if self.lane != Lane::Read || !(1..=projection::MAX_ASSEMBLY).contains(&len) {
            return Err(invalid("unfunded read assembly"));
        }
        let file = Image::empty()?;
        let mut end = 0;
        for (start, bytes) in pieces {
            if start < end || start > len || bytes.len() > len - start || bytes.is_empty() {
                return Err(invalid("unordered or oversized read projection"));
            }
            file.write_all_at(bytes, start as u64)?;
            end = start + bytes.len();
        }
        fcntl_add_seals(&file, SealFlags::WRITE | SealFlags::SHRINK)?;
        self.post(Op::Assemble, None, [(0, len), (0, 0)], None, Some(file), None)
    }

    pub(crate) fn install(self, member: &File, offset: u64, image: Image) -> io::Result<Pending> {
        self.post(Op::Install, Some(member), [(offset, image.len()), (0, 0)], Some(image), None, None)
    }

    pub(crate) fn relocate(self, member: &File, offset: u64, image: Image,
        payload: std::ops::Range<usize>, metadata: &[u8; RELOCATE_METADATA]) -> io::Result<Pending>
    {
        if image.get(payload.clone()).is_none() { return Err(invalid("relocation source out of bounds")); }
        self.post_packet(Op::Relocate, Some(member),
            [(offset, image.len()), (payload.start as u64, payload.len())],
            Some(image), None, None, Some(metadata))
    }

    fn post(self, op: Op, member: Option<&File>, ranges: [(u64, usize); 2],
        image: Option<Image>, output: Option<File>, original: Option<&File>) -> io::Result<Pending>
    {
        self.post_packet(op, member, ranges, image, output, original, None)
    }

    fn post_packet(mut self, op: Op, member: Option<&File>, ranges: [(u64, usize); 2],
        image: Option<Image>, output: Option<File>, original: Option<&File>,
        metadata: Option<&[u8]>) -> io::Result<Pending>
    {
        let length = operation_length(self.lane, op, ranges)?;
        if !self.lane.allows(op) || length == 0 || self.host.lost() {
            return Err(invalid("operation outside live host grant"));
        }
        let mut packet = [0; REQUEST];
        packet[..4].copy_from_slice(&MAGIC);
        packet[4] = op as u8;
        packet[8..16].copy_from_slice(&self.sequence.to_le_bytes());
        for (row, (offset, len)) in packet[16..].chunks_exact_mut(12).zip(ranges) {
            row[..8].copy_from_slice(&offset.to_le_bytes());
            row[8..].copy_from_slice(&(len as u32).to_le_bytes());
        }
        let buffer = image.as_ref().map(Image::file).or(output.as_ref());
        let slot = self.port().socket.as_fd();
        // A paid batch keeps this port and its sequence across a no-send
        // retry. Other lanes still return backpressure to their owner.
        let retry = (self.lane == Lane::Rebalance)
            .then(|| std::time::Instant::now() + std::time::Duration::from_secs(1));
        loop {
            let fence = self.host.0.fence.try_read().map_err(|_| invalid("host I/O closing"))?;
            if self.host.lost() { return Err(invalid("host I/O revoked before transfer")); }
            let lock = fence.as_ref().ok_or_else(|| invalid("host I/O closed"))?.as_fd();
            // SOCK_SEQPACKET sends the complete packet and rights or none.
            // Never wait for the socket with the revocation fence held.
            let flags = SendFlags::DONTWAIT;
            let result = match (member, buffer, original, metadata) {
                (Some(member), None, None, Some(meta)) if op == Op::Observe => {
                    send_slices(slot, &[IoSlice::new(&packet), IoSlice::new(meta)], REQUEST + meta.len(),
                        &[lock, member.as_fd()], flags)
                }
                (Some(member), Some(bytes), None, Some(meta)) if op == Op::Relocate => {
                    send_slices(slot, &[IoSlice::new(&packet), IoSlice::new(meta)], REQUEST + RELOCATE_METADATA,
                        &[lock, member.as_fd(), bytes.as_fd()], flags)
                }
                (Some(member), Some(bytes), Some(prior), None) if op == Op::Sync => {
                    send(slot, &packet, &[lock, member.as_fd(), bytes.as_fd(), prior.as_fd()], flags)
                }
                (Some(member), Some(bytes), None, None) => send(slot, &packet, &[lock, member.as_fd(), bytes.as_fd()], flags),
                (Some(fd), None, None, None) | (None, Some(fd), None, None) => send(slot, &packet, &[lock, fd.as_fd()], flags),
                _ => return Err(invalid("missing host operation input")),
            };
            drop(fence);
            match result {
                Ok(()) => break,
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                    let Some(deadline) = retry else { return Err(error); };
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
                    let timeout = Timespec { tv_sec: remaining.as_secs() as _, tv_nsec: remaining.subsec_nanos() as _ };
                    match poll(&mut [PollFd::new(&slot, PollFlags::OUT)], Some(&timeout)) {
                        Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
                        Ok(_) | Err(rustix::io::Errno::INTR) => (),
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => {
                    self.host.disconnect();
                    return Err(error);
                }
            }
        }
        self.posted = true;
        if let Some(lane) = self.lane.foreground_index() { self.host.0.budget.host_foreground_posted(lane); }
        Ok(Pending { offer: self, op, length, image, output, verification: None, mate: None, terminal: false,
            successful: false, refused_prefix: false, _wide: None })
    }
}

impl Pending {
    pub(crate) fn issuing_host(&self) -> &HostIo { &self.offer.host }
    pub fn readiness(&self) -> BorrowedFd<'_> { self.offer.port().socket.as_fd() }
    pub fn terminal(&self) -> bool { self.terminal }
    /// Only poll's checked wire reply can set terminal and clear posted.
    /// Neither a local verification failure nor a missing reply qualifies.
    pub(crate) fn reported_failure(&self) -> bool { self.terminal && !self.successful && !self.offer.posted }
    /// Keep a sealed observation on its own port until the semantic
    /// consumer has checked its pairs. No new request can use that debit.
    pub(crate) fn retain_observation(&mut self, image: Image) -> io::Result<()> {
        if self.op != Op::Observe || !self.successful || self.image.is_some() || self.length != image.len() {
            return Err(invalid("wrong checkpoint observation"));
        }
        self.image = Some(image);
        Ok(())
    }

    pub(crate) fn observation(&self) -> Option<&[u8]> {
        if self.op != Op::Observe { return None; }
        self.image.as_deref()
    }

    pub(crate) fn refused_prefix(&self) -> bool { self.terminal && self.refused_prefix }

    /// Return the next sequence on this very same debit for the mirror
    /// mate. Do not lose an already verified primary in a width-one race.
    pub(crate) fn read_framed_mate(mut self, member: &File, ranges: [(u64, usize); 2], wide: Option<&WideReadSpace>) -> io::Result<Pending> {
        if !self.terminal || !matches!(self.op, Op::Read | Op::WideRead) || !matches!(self.offer.lane, Lane::Read | Lane::Write)
            || self.output.is_some() || self.offer.posted
        { return Err(invalid("mate before primary collection")); }
        let mate = self.mate.take().filter(|leg| leg.ranges == ranges)
            .ok_or_else(|| invalid("mirror target differs from prepaid leg"))?;
        mate.send(self.next_offer()?, member, wide)
    }

    pub(crate) fn continue_barrier(self) -> io::Result<Offer> {
        if !matches!(self.op, Op::Sync | Op::Read | Op::Observe) || self.offer.lane != Lane::Barrier
            || self.op == Op::Observe && self.image.is_some()
            || !self.successful || self.output.is_some() || self.offer.host.lost()
        {
            return Err(invalid("barrier continuation needs its exact successful terminal"));
        }
        self.next_offer()
    }

    pub(crate) fn continue_rebalance(self) -> io::Result<Offer> {
        if self.offer.lane != Lane::Rebalance || !matches!(self.op, Op::Read | Op::Relocate)
            || !self.successful || self.output.is_some() || self.offer.host.lost()
        { return Err(invalid("relocation continuation needs its exact successful terminal")); }
        self.next_offer()
    }

    fn next_offer(self) -> io::Result<Offer> {
        if !self.terminal || self.offer.posted { return Err(invalid("operation still in flight")); }
        let mut offer = self.offer;
        let next = offer.port().next.load(Ordering::Acquire);
        if next == u64::MAX || next != offer.sequence + 1 {
            offer.host.disconnect();
            return Err(invalid("exhausted or stale continuation sequence"));
        }
        offer.sequence = next;
        Ok(offer)
    }

    pub(crate) fn take_install_witness(&mut self) -> Option<Image> {
        if self.terminal && self.op == Op::Install { self.image.take() } else { None }
    }

    /// Only detached callers wait here. A timeout is not terminal.
    pub(crate) fn wait_until(&mut self, deadline: std::time::Instant) -> io::Result<Completion> {
        loop {
            if let Some(result) = self.poll()? { return Ok(result); }
            self.issuing_host().wait_event(Some(self.readiness()), deadline)?;
        }
    }

    pub fn poll(&mut self) -> io::Result<Option<Completion>> {
        if self.terminal { return Err(invalid("duplicate host collection")); }
        let mut reply = [0; REPLY];
        let observed = match receive(self.readiness(), &mut reply, RecvFlags::DONTWAIT) {
            Ok([fd, None, None, None]) => fd,
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => return Ok(None),
            _ => {
                self.offer.host.disconnect();
                return Err(invalid("missing terminal host status"));
            }
        };
        let errno = i32::from_le_bytes(reply[8..12].try_into().unwrap());
        let preparing = self.op == Op::Prepare && errno == 0;
        let refused = self.op == Op::Sync && errno == rustix::io::Errno::NOSPC.raw_os_error() && reply[14] == 1;
        let short = self.op == Op::Relocate && errno == rustix::io::Errno::IO.raw_os_error() && reply[14] == 1;
        if reply[..8] != self.offer.sequence.to_le_bytes() || errno < 0 || reply[12] != self.op as u8
            || observed.is_some() != (self.op == Op::Observe && errno == 0)
            || !preparing && (reply[13..16] != [0, u8::from(refused || short), 0] || reply[16..] != [0; REPLY - 16])
        {
            self.offer.host.disconnect();
            return Err(invalid("mismatched host completion"));
        }
        self.terminal = true;
        self.successful = errno == 0;
        self.refused_prefix = refused;
        self.offer.posted = false;
        self.offer.settle_foreground();
        let port = self.offer.port();
        if matches!(self.offer.lane, Lane::Read | Lane::Write) {
            let count = if matches!(self.op, Op::Read | Op::WideRead) { &port.members } else { &port.other };
            count.store(count.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        port.next.store(self.offer.sequence + 1, Ordering::Release);
        if short { return Err(io::ErrorKind::WriteZero.into()); }
        if errno != 0 { return Err(io::Error::from_raw_os_error(errno)); }
        Ok(Some(match self.op {
            Op::Prepare => {
                let image = self.image.take().ok_or_else(|| invalid("lost prepare image"))?;
                // The worker points at a byte in the original sealed input.
                // A zero indication requires checking the entire original;
                // it is never sufficient evidence for discarding a write.
                let witness = u32::from_le_bytes([reply[13], reply[14], reply[15], 0]) as usize;
                let nonzero = match witness {
                    0 if image.iter().all(|&b| b == 0) => false,
                    n if n > 0 && image.get(n - 1).is_some_and(|&b| b != 0) => true,
                    _ => {
                        self.offer.host.disconnect();
                        return Err(invalid("invalid sparse write witness"));
                    }
                };
                Completion::Prepared(PreparedInput { image, digest: reply[16..].try_into().unwrap(), nonzero })
            }
            Op::Read | Op::WideRead | Op::Window | Op::Assemble => Completion::Read(Image::open(self.output.take().ok_or_else(|| invalid("lost read output"))?, self.length)?),
            Op::Observe => {
                let fd = observed.expect("checked observation reply");
                let image = Image::open(fd.into(), self.length).inspect_err(|_| self.offer.host.disconnect())?;
                Completion::Read(image)
            }
            Op::Install | Op::Relocate | Op::Sync => Completion::Done,
        }))
    }
}
