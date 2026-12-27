// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Host-wide lanes. A Pool buys connected slots once, not a thread or a
//! queue per mount. Each direction of a slot carries exactly one packet per
//! use. There is no fd lookup in another process and no path-based member open.
use crate::worker_budget::{WorkerBudget, WorkerPermit};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags,
    ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, Shutdown, shutdown};
pub use tidefs_linux_fsverity::host_buffer::Image;

mod service;
mod barrier;
pub(crate) use barrier::Barrier;
pub use service::serve;
pub(crate) use service::worker_directory;
#[cfg(test)]
pub(crate) use service::relocate_tests::fixture as relocation_test_host;

// HostExecutorWideAdmission: back the widest legal operation per port.
// A port never holds a second request or a second retained completion.
pub const MAX_IMAGE: usize = 512 * 1024;
// TIO4 READ-lane operation bit 7 fixes this independent wire bound.
pub(crate) const MAX_WIDE_READ_IMAGE: usize = 0x102000;
const MAX_WIDE_RECEIPT_FRAME: usize = 4096 + crate::RECORD_OVERHEAD_BYTES as usize;
const MAX_PORTS: usize = 8;
const REQUEST: usize = 40;
const REPLY: usize = 48;
// Full singleton selection and mirrored handoff must be understood
// before issue, not discovered after a selector has reached disk.
const MAGIC: [u8; 4] = *b"TIO4";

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
}

impl Lane {
    fn foreground_index(self) -> Option<usize> {
        match self { Self::Read => Some(0), Self::Write => Some(1), Self::WriteInput => Some(2), _ => None }
    }

    fn allows(self, op: Op) -> bool {
        matches!((self, op),
            (Self::Read | Self::Write | Self::Scrub | Self::Rebalance | Self::Trim, Op::Read)
            | (Self::Read, Op::Window | Op::Assemble | Op::WideRead)
            | (Self::WriteInput, Op::Prepare)
            | (Self::Write | Self::Scrub, Op::Install)
            | (Self::Rebalance, Op::Relocate)
            | (Self::Barrier, Op::Sync)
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
    file_assemblies: AtomicU64,
    forced: AtomicU64,
    final_drains: AtomicU64,
    retained_inputs: AtomicU64,
    publication: AtomicU64,
    refill: std::sync::OnceLock<Refill>,
    budget: WorkerBudget,
}

impl Import {
    // Called only during retirement while the exclusive fence lock is
    // held. A headless owner may never have polled the liveness sentinel;
    // a non-Barrier endpoint can also fail while the sentinel stays open.
    fn endpoints_open(&self) -> io::Result<bool> {
        let timeout = Timespec { tv_sec: 0, tv_nsec: 0 };
        for port in self.ports.iter().flatten() {
            // No offer is outstanding now. Readability (including EOF)
            // or an error means this is not an idle live endpoint.
            let mut probe = [PollFd::new(&port.socket, PollFlags::IN)];
            loop {
                match poll(&mut probe, Some(&timeout)) {
                    Ok(0) => break,
                    Ok(_) => return Ok(false),
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(true)
    }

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
    pub fn join(fence: File, cap: Option<u8>, budget: WorkerBudget) -> io::Result<Self> {
        let count = budget.limit(usize::from(cap.unwrap_or(4))).clamp(1, MAX_PORTS);
        let (provider, ports) = service::register(count)?;
        Ok(Self::from_registration(fence, provider, ports, budget))
    }

    fn from_registration(fence: File, provider: i32, ports: [Vec<Port>; LANES.len()], budget: WorkerBudget) -> Self {
        Self(Arc::new(Import { fence: RwLock::new(Some(fence)), provider, ports, lost: AtomicBool::new(false), parked: AtomicU64::new(0), read_results: AtomicU64::new(0), read_scratch: AtomicU64::new(0), wide_read: AtomicBool::new(false), file_assemblies: AtomicU64::new(0), forced: AtomicU64::new(0), final_drains: AtomicU64::new(0), retained_inputs: AtomicU64::new(0), publication: AtomicU64::new(0), refill: Default::default(), budget }))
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
        let mut fence = self.0.fence.write().unwrap();
        let drained = !self.lost()
            && self.0.parked.load(Ordering::Acquire) == 0
            && self.0.read_results.load(Ordering::Acquire) == 0
            && self.0.read_scratch.load(Ordering::Acquire) == 0
            && self.0.file_assemblies.load(Ordering::Acquire) == 0
            && self.0.publication.load(Ordering::Acquire) & PUBLICATION_BUSY == 0
            && !self.0.ports.iter().flatten().any(|port| port.busy.load(Ordering::Acquire));
        let open = if drained { self.0.endpoints_open() } else { Ok(false) };
        self.0.revoke_ports();
        if !open? {
            return Err(io::Error::other("host I/O did not drain before export"));
        }
        fence.take();
        Ok(())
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

    /// One bounded file graph per WRITE port plus the protected prefix.
    /// A frame brought in to reconstruct a partial overwrite belongs to
    /// this working set, not to the unrelated reader's return space.
    pub fn reserve_file_assembly(&self) -> Option<FileAssembly> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() { return None; }
        let limit = 1 + self.0.ports[Lane::Write as usize].len() as u64;
        self.0.file_assemblies.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < limit).then_some(n + 1)
        }).ok()?;
        Some(FileAssembly { host: self.clone(), waiting: false })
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

// Shared between sibling datasets and block devices. A selector counts
// even while it changes executor slots. A checkpoint cannot take a cut
// through this gap and republish the same funded keys synchronously.
#[must_use]
pub struct CheckpointTurn(HostIo, u64);

impl CheckpointTurn {
    pub fn permits_follower(&self) -> bool { self.1 & PRIOR_WRITE == 0 }

    pub fn belongs_to(&self, host: &HostIo) -> bool {
        self.permits_follower() && Arc::ptr_eq(&self.0.0, &host.0)
    }

    /// Check the exact original pre-post ticket. Loss never changes its
    /// class: callers decide fallback policy from the ticket, not liveness.
    pub fn publication_host(&self) -> Option<&HostIo> {
        let expected = self.1 | u64::from(!self.permits_follower());
        (!self.0.lost() && self.0.0.publication.load(Ordering::Acquire) == expected).then_some(&self.0)
    }
}

pub(crate) struct InstallTurn(HostIo);
// WORK keeps ordinary installs excluded even if the caller drops HELD
// too early. At most one unselectable range may coexist, either charged
// before the cut or issued from its sealed successor's residual credit.
// A volume cut across a prior file WRITE never takes a second follower.
pub(crate) struct CheckpointCustody(HostIo, u64);

const CHECKPOINT_HELD: u64 = 1 << 63;
const CHECKPOINT_WORK: u64 = 1 << 62;
const CHECKPOINT_FLAGS: u64 = CHECKPOINT_HELD | CHECKPOINT_WORK;
const INSTALL_MASK: u64 = 0xff;
const FOLLOWER_UNIT: u64 = INSTALL_MASK + 1;
const FOLLOWER_MASK: u64 = 3 * FOLLOWER_UNIT;
const PRIOR_WRITE: u64 = 4 * FOLLOWER_UNIT;
const CHECKPOINT_INCREMENT: u64 = 2 * PRIOR_WRITE;
const ACTIVITY: u64 = INSTALL_MASK | FOLLOWER_MASK;
const PUBLICATION_BUSY: u64 = CHECKPOINT_FLAGS | PRIOR_WRITE | ACTIVITY;

// A pressure notice reserves one opportunity for the existing management
// loop. It is not a new job queue or permission to write a member. The
// guard is owned only by that loop; shutdown disarms it before draining.
pub type RefillWake = Arc<(std::sync::Mutex<()>, std::sync::Condvar)>;
#[derive(Debug)]
struct Refill {
    // Absolute end of the short drain preference, relative to this
    // registration. Never freeze admission behind a stopped manager.
    state: AtomicU64,
    start: std::time::Instant,
    wake: RefillWake,
}
const OFF: u64 = 0;
const WATCHING: u64 = 1;
const DEFERRED: u64 = 2;
const DRAIN_MICROS: u64 = 5_000;

impl Refill {
    fn now(&self) -> u64 { self.start.elapsed().as_micros() as u64 }
}

/// A final drain prevents a new background inventory turn. It does not
/// reserve the selector, cancel a turn or prevent already admitted I/O.
#[must_use]
pub struct MaintenancePause(HostIo);

impl Drop for MaintenancePause {
    fn drop(&mut self) {
        self.0.0.final_drains.fetch_sub(1, Ordering::Release);
    }
}

impl HostIo {
    pub fn pause_maintenance(&self) -> MaintenancePause {
        // Every live pause holds an Arc to this same import, so the
        // reference-count ceiling is reached before this counter can wrap.
        let pause = MaintenancePause(self.clone());
        self.0.final_drains.fetch_add(1, Ordering::AcqRel);
        pause
    }

    pub fn maintenance_paused(&self) -> bool {
        self.0.final_drains.load(Ordering::Acquire) != 0
    }
}

pub struct RefillWatch(HostIo);

impl RefillWatch {
    /// A busy writer may have outlasted the last preference. Only the
    /// manager may renew it, and only after the cooldown. Do not rely on
    /// the next successful placement to re-arm a saturated runway.
    pub fn retry_deferred(&self) {
        let Some(watch) = self.0.0.refill.get() else { return; };
        let _ = watch.state.compare_exchange(DEFERRED, watch.now().saturating_add(DRAIN_MICROS),
            Ordering::AcqRel, Ordering::Acquire);
    }
}

impl Drop for RefillWatch {
    fn drop(&mut self) {
        if let Some(watch) = self.0.0.refill.get() { watch.state.store(OFF, Ordering::Release); }
    }
}

impl HostIo {
    pub fn watch_refills(&self, wake: RefillWake) -> Option<RefillWatch> {
        self.0.refill.set(Refill { state: WATCHING.into(), start: std::time::Instant::now(), wake }).ok()?;
        Some(RefillWatch(self.clone()))
    }

    /// Only the bounded drain preference holds new physical work. Once
    /// it expires the notice is still visible to the management loop.
    pub fn refill_requested(&self) -> bool {
        self.0.refill.get().is_some_and(|watch| {
            let end = watch.state.load(Ordering::Acquire);
            end > DEFERRED && watch.now() < end
        })
    }

    pub fn refill_notified(&self) -> bool {
        self.0.refill.get().is_some_and(|watch| watch.state.load(Ordering::Acquire) > DEFERRED)
    }

    /// Includes a deferred notice. Waiting for the manager to reprice
    /// must not extend the preference used by physical admission.
    pub fn refill_pending(&self) -> bool {
        self.0.refill.get().is_some_and(|watch| watch.state.load(Ordering::Acquire) > WATCHING)
    }

    /// Wake the existing import manager. This grants no capacity or right
    /// to checkpoint, and does not extend an outstanding preference.
    pub fn request_refill(&self) {
        let Some(watch) = self.0.refill.get() else { return; };
        if watch.state.compare_exchange(WATCHING, watch.now().saturating_add(DRAIN_MICROS),
            Ordering::AcqRel, Ordering::Acquire).is_ok()
        {
            // Pair with the management loop's predicate test before sleep.
            let (gate, ready) = &*watch.wake;
            let _guard = gate.lock().unwrap_or_else(|poison| poison.into_inner());
            ready.notify_one();
        }
    }

    /// This is not a new low-water observation. A denied attempt gives
    /// the writers time to make progress while one retry remains owed.
    pub fn defer_refill(&self) {
        if let Some(watch) = self.0.refill.get() {
            let _ = watch.state.fetch_update(Ordering::AcqRel, Ordering::Acquire,
                // Taking a cut consumed the edge. A still-pinned or
                // denied reprice must restore the debt even in WATCHING.
                |state| (state != OFF).then_some(DEFERRED));
        }
    }

    /// Only after every posted selector and disjoint body has settled.
    /// A periodic reprice needs no edge; a live raw pin can outlast the
    /// last successful installation. The owner rechecks all credit next.
    pub fn try_refill(&self) -> Option<CheckpointTurn> {
        let watch = self.0.refill.get()?;
        if self.commit_requested() { return None; }
        let turn = self.cut(false, true)?;
        watch.state.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |state| (state != OFF).then_some(WATCHING)).ok()?;
        Some(turn)
    }
}

impl HostIo {
    pub(crate) fn begin_install(&self) -> Option<InstallTurn> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() || self.commit_requested() || self.refill_requested() { return None; }
        self.0.publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (state & CHECKPOINT_FLAGS == 0 && state & INSTALL_MASK < MAX_PORTS as u64)
                .then(|| state + 1)
        }).ok()?;
        Some(InstallTurn(self.clone()))
    }

    pub(crate) fn begin_checkpoint_follower(&self) -> Option<InstallTurn> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() || self.commit_requested() || self.refill_requested() { return None; }
        self.0.publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (state & PUBLICATION_BUSY == CHECKPOINT_FLAGS).then(|| state + 1)
        }).ok()?;
        Some(InstallTurn(self.clone()))
    }

    pub fn commit_requested(&self) -> bool { self.0.forced.load(Ordering::Acquire) != 0 }

    pub fn try_checkpoint(&self) -> Option<CheckpointTurn> { self.cut(false, false) }

    pub(crate) fn cut_over_file(&self) -> Option<CheckpointTurn> { self.cut(true, false) }

    fn cut(&self, prior_file: bool, refill: bool) -> Option<CheckpointTurn> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() || (!refill && (self.commit_requested() || self.refill_requested())) { return None; }
        let flag = if prior_file { PRIOR_WRITE } else { 0 };
        let prior = self.0.publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            if state & PUBLICATION_BUSY != u64::from(prior_file) { return None; }
            let next = state.checked_add(CHECKPOINT_INCREMENT)?;
            (next < CHECKPOINT_WORK).then_some(next | flag | CHECKPOINT_HELD)
        }).ok()?;
        let token = ((prior + CHECKPOINT_INCREMENT) & !ACTIVITY) | flag | CHECKPOINT_HELD;
        Some(CheckpointTurn(self.clone(), token))
    }

    pub(crate) fn claim_checkpoint(&self) -> Option<CheckpointCustody> {
        let _open = self.0.fence.try_read().ok()?;
        if self.lost() { return None; }
        let held = self.0.publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            let busy = state & PUBLICATION_BUSY;
            (busy == CHECKPOINT_HELD || busy == (CHECKPOINT_HELD | PRIOR_WRITE | 1))
                .then_some(state | CHECKPOINT_WORK)
        }).ok()?;
        Some(CheckpointCustody(self.clone(), held & !ACTIVITY))
    }

    pub(crate) fn holds_stamp(&self, stamp: u64) -> bool {
        !self.lost() && self.0.publication.load(Ordering::Acquire) & !ACTIVITY == stamp
    }

    pub fn checkpoint_active(&self) -> bool {
        self.0.publication.load(Ordering::Acquire) & (CHECKPOINT_HELD | CHECKPOINT_WORK) != 0
    }

    pub fn installing(&self) -> bool {
        self.0.publication.load(Ordering::Acquire) & INSTALL_MASK != 0
    }
}

impl InstallTurn {
    /// Called only after the provider has accepted the disjoint batch.
    /// The original checkpoint still has the exclusive Pool authority.
    pub(crate) fn record_follower(&self, receipts: usize) -> bool {
        (1..=3).contains(&receipts) && self.0.0.publication.fetch_update(
            Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & PUBLICATION_BUSY == (CHECKPOINT_FLAGS | 1))
                    .then_some(state | (receipts as u64 * FOLLOWER_UNIT))
            },
        ).is_ok()
    }
}

impl Drop for InstallTurn {
    fn drop(&mut self) { self.0.0.publication.fetch_sub(1, Ordering::Release); }
}

impl Drop for CheckpointTurn {
    fn drop(&mut self) {
        let _ = self.0.0.publication.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (state & !(CHECKPOINT_WORK | ACTIVITY) == self.1).then_some(state & !(CHECKPOINT_HELD | PRIOR_WRITE))
        });
    }
}

impl CheckpointCustody {
    pub(crate) fn stamp(&self) -> u64 { self.1 }

    pub(crate) fn prior_file(&self) -> bool { self.1 & PRIOR_WRITE != 0 }

    fn exact(&self, state: u64) -> bool {
        !self.0.lost() && state & !ACTIVITY == (self.1 | CHECKPOINT_WORK)
            && (!self.prior_file() || state & ACTIVITY == 1)
    }

    pub(crate) fn current(&self) -> bool { self.exact(self.0.0.publication.load(Ordering::Acquire)) }

    pub(crate) fn next_generation(&self, root: u64) -> Option<u64> {
        let state = self.0.0.publication.load(Ordering::Acquire);
        if !self.exact(state) { return None; }
        root.checked_add(1 + ((state & FOLLOWER_MASK) / FOLLOWER_UNIT))
    }

    pub(crate) fn fence(&self) { self.0.disconnect(); }
}

impl Drop for CheckpointCustody {
    fn drop(&mut self) { self.0.0.publication.fetch_and(!(CHECKPOINT_WORK | FOLLOWER_MASK), Ordering::Release); }
}

#[must_use]
pub struct FileAssembly {
    host: HostIo,
    waiting: bool,
}

impl FileAssembly {
    pub(crate) fn host(&self) -> &HostIo { &self.host }

    /// A closed, already materialized graph may owe a forced checkpoint.
    /// Stop admitting new installers, but let original jobs collect all
    /// their barriers. Only this bounded, still-owned assembly can wait.
    pub fn request_forced_commit(&mut self) {
        if !self.waiting {
            self.host.0.forced.fetch_add(1, Ordering::AcqRel);
            self.waiting = true;
        }
    }

    pub fn await_forced_commit(&mut self) -> Option<CheckpointTurn> {
        if !self.waiting { return None; }
        let turn = self.host.cut(false, true)?;
        self.release_wait();
        Some(turn)
    }

    fn release_wait(&mut self) {
        if self.waiting {
            self.host.0.forced.fetch_sub(1, Ordering::Release);
            self.waiting = false;
        }
    }
}

impl Drop for FileAssembly {
    fn drop(&mut self) {
        self.release_wait();
        self.host.0.file_assemblies.fetch_sub(1, Ordering::Release);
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

/// A submitted operation retains its completion charge. The caller owns
/// the corresponding physical pin and the exact expected view separately.
#[derive(Debug)]
#[must_use = "collect or fence the exact operation before reusing a member range"]
pub struct Pending {
    offer: Offer,
    op: Op,
    length: usize,
    image: Option<Image>,
    output: Option<File>,
    terminal: bool,
    refused_prefix: bool,
    _wide: Option<WideReadSpace>,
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
mod retire_tests {
    use super::*;
    use rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};

    fn endpoints() -> (HostIo, [Option<OwnedFd>; LANES.len()]) {
        let mut peers = std::array::from_fn(|_| None);
        let ports = std::array::from_fn(|i| {
            let (socket, peer) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None).unwrap();
            peers[i] = Some(peer);
            vec![Port { socket, busy: AtomicBool::new(false), next: AtomicU64::new(1),
                other: AtomicU64::new(0), members: AtomicU64::new(0) }]
        });
        (HostIo::from_registration(Image::empty().unwrap(), 0, ports, WorkerBudget::new(Some(0))), peers)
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

fn operation_length(op: Op, ranges: [(u64, usize); 2]) -> io::Result<usize> {
    if ranges[0].1 == 0 || matches!(op, Op::Prepare | Op::Assemble) && ranges[0].0 != 0 {
        return Err(invalid("missing primary host I/O range"));
    }
    if op == Op::Relocate {
        let (_, total) = ranges[0];
        let (start, body) = ranges[1];
        if start != RELOCATE_PAYLOAD_AT as u64 || body == 0
            || body.checked_add(RELOCATE_METADATA) != Some(total)
        { return Err(invalid("invalid relocation frame ranges")); }
        return checked_length([ranges[0], (0, 0)], MAX_IMAGE);
    }
    if op == Op::WideRead {
        let length = checked_length(ranges, MAX_WIDE_READ_IMAGE)?;
        if length <= MAX_IMAGE || !(1..=MAX_WIDE_RECEIPT_FRAME).contains(&ranges[1].1) {
            return Err(invalid("invalid wide framed READ size"));
        }
        return Ok(length);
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

    pub fn prepare(self, bytes: &[u8]) -> io::Result<Pending> {
        if !(1..=MAX_IMAGE).contains(&bytes.len()) { return Err(invalid("invalid preparation size")); }
        self.prepare_image(Image::copy_from(bytes)?)
    }

    pub fn prepare_image(self, image: Image) -> io::Result<Pending> {
        self.post(Op::Prepare, None, [(0, image.len()), (0, 0)], Some(image), None, None)
    }

    pub(crate) fn read(self, member: &File, ranges: [(u64, usize); 2]) -> io::Result<Pending> {
        self.post(Op::Read, Some(member), ranges, None, Some(Image::empty()?), None)
    }

    pub(crate) fn read_framed(self, member: &File, ranges: [(u64, usize); 2], wide: Option<&WideReadSpace>) -> io::Result<Pending> {
        if ranges[0].1.saturating_add(ranges[1].1) <= MAX_IMAGE { return self.read(member, ranges); }
        let wide = wide.filter(|space| space.belongs_to(&self.host))
            .ok_or_else(|| invalid("wide READ has no debit from its issuing import"))?;
        operation_length(Op::WideRead, ranges)?;
        let mut pending = self.post(Op::WideRead, Some(member), ranges, None, Some(Image::empty()?), None)?;
        pending._wide = Some(wide.clone());
        Ok(pending)
    }

    /// Read a previously admitted immutable cache or overlay interval. The
    /// worker makes the one reply copy, never another member read or an
    /// expansion to the surrounding frame. The owner retains the original
    /// evidence until collection; a returned image alone proves no identity.
    pub fn window(self, source: &Image, offset: usize, len: usize) -> io::Result<Pending> {
        if !(1..=MAX_IMAGE).contains(&len) || !offset.checked_add(len).is_some_and(|end| end <= source.len()) {
            return Err(invalid("cache projection outside captured interval"));
        }
        self.post(Op::Window, Some(source.file()), [(offset as u64, len), (0, 0)], None,
            Some(Image::empty()?), None)
    }

    pub(crate) fn window_with_wide(self, source: &Image, offset: usize, len: usize, wide: Option<&WideReadSpace>) -> io::Result<Pending> {
        let mut pending = self.window(source, offset, len)?;
        pending._wide = wide.cloned();
        Ok(pending)
    }

    /// One pre-funded logical reply, not a second cache or member fill.
    /// Capture just the resident pieces at their final offsets. The READ
    /// worker may finish the zero tail and seal the length; no descriptor
    /// can change the captured bytes or shorten the original projection.
    pub fn assemble<'a>(self, len: usize, pieces: impl IntoIterator<Item = (usize, &'a [u8])>) -> io::Result<Pending> {
        use rustix::fs::{fcntl_add_seals, SealFlags};
        use std::os::unix::fs::FileExt;
        if self.lane != Lane::Read || !(1..=MAX_IMAGE).contains(&len) {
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
        metadata: Option<&[u8; RELOCATE_METADATA]>) -> io::Result<Pending>
    {
        let length = operation_length(op, ranges)?;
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
        let fence = self.host.0.fence.try_read().map_err(|_| invalid("host I/O closing"))?;
        if self.host.lost() { return Err(invalid("host I/O revoked before transfer")); }
        let lock = fence.as_ref().ok_or_else(|| invalid("host I/O closed"))?.as_fd();
        // SOCK_SEQPACKET transfers the entire bounded header and all rights
        // atomically. No stream prefix may be mistaken for a clean refusal.
        // Never block with the revocation fence held, even if a delivered
        // open description's shared status flags have been changed.
        let flags = SendFlags::DONTWAIT;
        let result = match (member, buffer, original, metadata) {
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
        if let Err(error) = result {
            if !matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) {
                self.host.disconnect();
            }
            return Err(error);
        }
        self.posted = true;
        if let Some(lane) = self.lane.foreground_index() { self.host.0.budget.host_foreground_posted(lane); }
        Ok(Pending { offer: self, op, length, image, output, terminal: false, refused_prefix: false, _wide: None })
    }
}

impl Pending {
    pub fn readiness(&self) -> BorrowedFd<'_> { self.offer.port().socket.as_fd() }
    pub fn terminal(&self) -> bool { self.terminal }
    pub(crate) fn refused_prefix(&self) -> bool { self.terminal && self.refused_prefix }

    /// Return the next sequence on this very same debit for the mirror
    /// mate. Do not lose an already verified primary in a width-one race.
    pub(crate) fn read_mate(self, member: &File, ranges: [(u64, usize); 2]) -> io::Result<Pending> {
        self.read_framed_mate(member, ranges, None)
    }

    pub(crate) fn read_framed_mate(self, member: &File, ranges: [(u64, usize); 2], wide: Option<&WideReadSpace>) -> io::Result<Pending> {
        if !self.terminal || !matches!(self.op, Op::Read | Op::WideRead) || !matches!(self.offer.lane, Lane::Read | Lane::Write)
            || self.output.is_some() || self.offer.posted
        { return Err(invalid("mate before primary collection")); }
        let mut offer = self.offer;
        let next = offer.port().next.load(Ordering::Acquire);
        if next == u64::MAX || next != offer.sequence + 1 {
            offer.host.disconnect();
            return Err(invalid("exhausted or stale mate sequence"));
        }
        offer.sequence = next;
        offer.read_framed(member, ranges, wide)
    }

    pub(crate) fn take_install_witness(&mut self) -> Option<Image> {
        if self.terminal && self.op == Op::Install { self.image.take() } else { None }
    }

    /// Only detached callers wait here. A timeout is not terminal.
    pub(crate) fn wait_until(&mut self, deadline: std::time::Instant) -> io::Result<Completion> {
        loop {
            if let Some(result) = self.poll()? { return Ok(result); }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
            let socket = self.readiness();
            let mut fds = [PollFd::new(&socket, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Err(rustix::io::Errno::INTR) | Ok(_) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn poll(&mut self) -> io::Result<Option<Completion>> {
        if self.terminal { return Err(invalid("duplicate host collection")); }
        let mut reply = [0; REPLY];
        match receive(self.readiness(), &mut reply, RecvFlags::DONTWAIT) {
            Ok([None, None, None, None]) => {}
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => return Ok(None),
            _ => {
                self.offer.host.disconnect();
                return Err(invalid("missing terminal host status"));
            }
        }
        let errno = i32::from_le_bytes(reply[8..12].try_into().unwrap());
        let preparing = self.op == Op::Prepare && errno == 0;
        let refused = self.op == Op::Sync && errno == rustix::io::Errno::NOSPC.raw_os_error() && reply[14] == 1;
        let short = self.op == Op::Relocate && errno == rustix::io::Errno::IO.raw_os_error() && reply[14] == 1;
        if reply[..8] != self.offer.sequence.to_le_bytes() || errno < 0 || reply[12] != self.op as u8
            || !preparing && (reply[13..16] != [0, u8::from(refused || short), 0] || reply[16..] != [0; REPLY - 16])
        {
            self.offer.host.disconnect();
            return Err(invalid("mismatched host completion"));
        }
        self.terminal = true;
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
            Op::Install | Op::Relocate | Op::Sync => Completion::Done,
        }))
    }
}
