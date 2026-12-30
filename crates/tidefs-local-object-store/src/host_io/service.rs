// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A host instance has one registration listener. No key material, catalog
//! or filesystem authority is inherited from the launching Pool. Only the
//! long-lived reservation endpoints are registered with the lane pollers.
use super::*;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{fcntl_getfl, fcntl_setfl, flock, FlockOperation, OFlags};
use rustix::net::{connect as connect_socket, socket_with, socketpair, AddressFamily, SocketAddrUnix,
    SocketFlags, SocketType};
use rustix::pipe::{pipe_with, splice, PipeFlags, SpliceFlags};
use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt, FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tidefs_linux_fsverity::host_buffer::ReadySet;

const ROOT: &str = "/run/tidefs";
const DIRECTORY: &str = "/run/tidefs/host-io";
const LISTENER: &str = "/run/tidefs/host-io/register";
const STARTUP: Duration = Duration::from_secs(5);
const MAX_LANE_SLOTS: usize = 128;
const MAX_PENDING_ADMISSIONS: usize = 16;

#[cfg(test)]
thread_local! {
    static SHORT_RELOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn private_directory() -> io::Result<()> {
    if rustix::process::geteuid().as_raw() != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    for (path, forbidden) in [(ROOT, 0o022), (DIRECTORY, 0o077)] {
        match DirBuilder::new().mode(0o700).create(path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || meta.uid() != 0 || meta.mode() & forbidden != 0 {
            return Err(invalid("untrusted host I/O directory"));
        }
    }
    Ok(())
}

pub(crate) fn worker_directory() -> io::Result<&'static std::path::Path> {
    private_directory()?;
    Ok(std::path::Path::new(DIRECTORY))
}

fn authenticate(stream: &UnixStream) -> io::Result<()> {
    if rustix::net::sockopt::socket_peercred(stream)?.uid.as_raw() != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

fn connect_once() -> io::Result<UnixStream> {
    let socket = socket_with(AddressFamily::UNIX, SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
    // A full AF_UNIX backlog must not block an import beyond startup.
    connect_socket(&socket, &SocketAddrUnix::new(LISTENER)?)?;
    fcntl_setfl(&socket, fcntl_getfl(&socket)? & !OFlags::NONBLOCK)?;
    Ok(UnixStream::from(socket))
}

fn launch() -> io::Result<()> {
    // Get a reaper before spawning. Failing to create a thread after
    // spawn would strand an unreapable child in the launching import.
    let (send_child, receive_child) = std::sync::mpsc::sync_channel::<std::process::Child>(1);
    thread::Builder::new().name("tidefs-io-reap".into()).spawn(move || {
        if let Ok(mut child) = receive_child.recv() { let _ = child.wait(); }
    })?;
    let mut command = Command::new("/proc/self/exe");
    tidefs_linux_fsverity::host_buffer::isolate_provider(&mut command);
    let child = command.arg0("tidefs-io")
        .env_clear().current_dir("/").process_group(0)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    // The receiver has no exit path before it receives the child.
    send_child.send(child).map_err(|error| {
        let mut child = error.0;
        let _ = child.kill();
        let _ = child.wait();
        io::Error::other("host I/O reaper disappeared")
    })
}

fn connect(deadline: Instant) -> io::Result<UnixStream> {
    private_directory()?;
    let mut launched = false;
    loop {
        remaining(deadline)?;
        match connect_once() {
            Ok(stream) => {
                authenticate(&stream)?;
                return Ok(stream);
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
                if !launched {
                    // Competing starters serialize on the directory. A
                    // full backlog alone is not a reason to launch again.
                    launch()?;
                    launched = true;
                }
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
            Err(error) => return Err(error),
        }
        thread::sleep(remaining(deadline)?.min(Duration::from_millis(10)));
    }
}

fn width(lane: Lane, requested: usize) -> usize {
    match lane {
        Lane::Read | Lane::Write | Lane::WriteInput => requested,
        _ => 1,
    }
}

// A boot contract is exact, never a request to negotiate down. The high
// bit puts the width outside the old width-only registration space. Lane
// rights cannot be sent until the actual dispatch table matches, including
// Scrub replacement writes and independent WRITE_INPUT preparation.
const OPERATIONS: [Op; 9] = [Op::Prepare, Op::Read, Op::Install, Op::Sync, Op::Window, Op::Assemble, Op::Relocate, Op::WideRead, Op::Observe];
const REGISTRATION: usize = 9 + LANES.len();
// Standalone first byte, no SCM_RIGHTS, followed by EOF. This extends
// refusal only; the negotiated contract and all successful replies stay exact.
const CAPACITY_REFUSED: u8 = 0xff;
// Older providers understood the handoff plan but refused block media
// after selecting both roots. Reject either mismatch before lending rights.
const REQUIRED_FEATURES: u8 = 0x80 | 0x40 | 0x20 | 0x10; // lanes, handoff, repack, return loans
const MAX_ENDPOINTS: usize = 3 * MAX_PORTS + (LANES.len() - 3);

fn contract(count: usize) -> io::Result<[u8; REGISTRATION]> {
    if !(1..=MAX_PORTS).contains(&count) { return Err(invalid("unknown host I/O width")); }
    let mut bytes = [0; REGISTRATION];
    bytes[..4].copy_from_slice(&MAGIC);
    bytes[4..9].copy_from_slice(&[REQUIRED_FEATURES | count as u8, REQUEST as u8, REPLY as u8,
        (MAX_IMAGE >> 16) as u8, (barrier::LIMIT >> 10) as u8]);
    for lane in LANES {
        for op in OPERATIONS {
            if !lane.allows(op) { continue; }
            // Masks are lane-local. Bit 7 means wide input on READ and
            // a sealed range vector on Barrier. Neither can run on the other.
            let flag = if op == Op::Observe { 0x80 } else { 1 << (op as u8 - 1) };
            let mask = &mut bytes[9 + lane as usize];
            debug_assert_eq!(*mask & flag, 0);
            *mask |= flag;
        }
    }
    Ok(bytes)
}

type Registration = (i32, [Vec<Port>; LANES.len()], Vec<File>);

pub(super) fn register(count: usize) -> io::Result<Option<Registration>> {
    // None is a proved pre-lend refusal. Do not retry transport errors,
    // partial replies or even explicit exhaustion inside this exchange.
    let deadline = Instant::now() + STARTUP;
    register_with(connect(deadline)?, count, deadline)
}

// Once connected, the authenticated Unix peer must have created every
// distinct connected, nonblocking packet socket. recvmsg already applied
// CLOEXEC atomically. Do not repair flags on a shared open description.
fn accept_endpoint(socket: &OwnedFd, pid: i32, uid: u32, installed: &[u64]) -> io::Result<u64> {
    let peer = rustix::net::sockopt::socket_peercred(socket)?;
    if peer.uid.as_raw() != uid || peer.pid.as_raw_pid() != pid
        || rustix::net::sockopt::socket_type(socket)? != SocketType::SEQPACKET
        || !fcntl_getfl(socket)?.contains(OFlags::NONBLOCK)
    { return Err(invalid("wrong host endpoint")); }
    let id = rustix::fs::fstat(socket)?.st_ino as u64;
    if installed.contains(&id) { return Err(invalid("duplicate host endpoint")); }
    Ok(id)
}

// The server closes the registration stream after publishing its rows
// (or shutting down a failed grant), not after merely sending the last fd.
fn finish_response(stream: &UnixStream, deadline: Instant) -> io::Result<()> {
    loop {
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        match receive(stream.as_fd(), &mut [0], RecvFlags::empty()) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid("trailing host registration data")),
        }
    }
}

fn register_with(mut stream: UnixStream, count: usize, deadline: Instant) -> io::Result<Option<Registration>> {
    let provider = rustix::net::sockopt::socket_peercred(&stream)?;
    let pid = provider.pid.as_raw_pid();
    let request = contract(count)?;
    let mut rest = request.as_slice();
    while !rest.is_empty() {
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        match stream.write(rest) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => rest = &rest[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    let mut ports = std::array::from_fn(|i| Vec::with_capacity(width(LANES[i], count)));
    let mut identities = [0_u64; MAX_ENDPOINTS];
    let mut received = 0;
    let mut capacity = Vec::with_capacity(capacity::units(count));
    for (lane, row) in LANES.into_iter().zip(&mut ports) {
        for _ in 0..width(lane, count) {
            stream.set_read_timeout(Some(remaining(deadline)?))?;
            let mut reply = [0];
            let rights = receive(stream.as_fd(), &mut reply, RecvFlags::empty())?;
            if reply == [CAPACITY_REFUSED] {
                if received != 0 || rights.iter().any(Option::is_some) {
                    return Err(invalid("capacity refusal after lending an endpoint"));
                }
                finish_response(&stream, deadline)?;
                return Ok(None);
            }
            let [Some(socket), rest @ ..] = rights else {
                return Err(invalid("invalid host slot descriptor"));
            };
            if lane == Lane::Rebalance {
                capacity.extend(rest.into_iter().flatten().map(File::from));
                capacity::accept(&capacity, count, provider.uid.as_raw())?;
            } else if rest.iter().any(Option::is_some) { return Err(invalid("early capacity descriptors")); }
            if reply != [lane as u8] { return Err(invalid("invalid host lane")); }
            identities[received] = accept_endpoint(&socket, pid, provider.uid.as_raw(), &identities[..received])?;
            received += 1;
            row.push(Port { socket, busy: AtomicBool::new(false), next: AtomicU64::new(1), other: AtomicU64::new(0), members: AtomicU64::new(0) });
        }
    }
    finish_response(&stream, deadline)?;
    remaining(deadline)?;
    if !endpoints_open(&ports)? {
        return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "host registration lost during startup"));
    }
    Ok(Some((pid, ports, capacity)))
}

struct Endpoint {
    socket: Arc<OwnedFd>,
    next: u64,
    // One account for the import, not one weight per connected port. All
    // changes to the account are under this lane's scheduling lock.
    account: Arc<ServiceAccount>,
}

const COST_UNIT: u64 = 16 * 1024;
const DATA_SYNC_UNITS: u64 = 8;
const FULL_SYNC_UNITS: u64 = 16;
// Recent host work affects ranking without exporting permanent debt into
// a lane floor. The window is in completed work, not wall time.
const HOST_DEBT_WINDOW: u64 = 4 * framed_cost(MAX_RELOCATION as u64);

const fn framed_cost(bytes: u64) -> u64 { 1 + bytes.div_ceil(COST_UNIT) }

const fn running_cost(lane: Lane) -> u64 {
    match lane {
        Lane::Read => framed_cost(MAX_WIDE_READ_IMAGE as u64),
        Lane::Rebalance => framed_cost(MAX_RELOCATION as u64),
        // Two body passes plus repeated control writes/readbacks and the
        // full-sync levy. Stay conservative until member attempts are known.
        Lane::Barrier => framed_cost((2 * MAX_IMAGE + 3 * barrier::LIMIT) as u64) + FULL_SYNC_UNITS,
        Lane::WriteInput => framed_cost((2 * MAX_IMAGE) as u64),
        _ => framed_cost(MAX_IMAGE as u64),
    }
}

/// Attempted local work, not elapsed time or bytes the kernel happens to
/// flush. Increment just before I/O; short or failed calls are still work.
#[derive(Default)]
pub(super) struct Work {
    bytes: u64,
    sync: u64,
}

impl Work {
    pub(super) fn attempt(&mut self, bytes: usize) { self.bytes += bytes as u64; }
    pub(super) fn barrier(&mut self, full: bool) { self.sync += if full { FULL_SYNC_UNITS } else { DATA_SYNC_UNITS }; }
    fn units(&self) -> u64 { framed_cost(self.bytes) + self.sync }
}

#[derive(Default)]
struct ServiceClock(AtomicU64);

struct ImportAccount {
    clock: Arc<ServiceClock>,
    settled: AtomicU64,
    running: AtomicU64,
    cancelled: AtomicBool,
    _capacity: Vec<File>,
}

impl ImportAccount {
    fn new(clock: Arc<ServiceClock>) -> Self {
        Self { clock, settled: AtomicU64::new(0), running: AtomicU64::new(0), cancelled: AtomicBool::new(false), _capacity: Vec::new() }
    }

    fn pressure(&self, floor: u64) -> u64 {
        self.settled.load(Ordering::Relaxed).saturating_sub(floor)
            .saturating_add(self.running.load(Ordering::Relaxed))
    }

    fn settle(&self, units: u64, pending: u64) {
        if units != 0 {
            let progress = self.clock.0.fetch_add(units, Ordering::Relaxed);
            let floor = progress.saturating_sub(HOST_DEBT_WINDOW);
            let _ = self.settled.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
                |past| Some(past.max(floor).saturating_add(units)));
        }
        self.running.fetch_sub(pending, Ordering::Relaxed);
    }
}

struct ServiceAccount {
    owner: Arc<ImportAccount>,
    settled: AtomicU64,
    running: AtomicU64,
}

impl ServiceAccount {
    fn new(owner: Arc<ImportAccount>) -> Self { Self { owner, settled: AtomicU64::new(0), running: AtomicU64::new(0) } }
}

#[cfg(test)]
impl Default for ServiceAccount {
    fn default() -> Self { Self::new(Arc::new(ImportAccount::new(Arc::default()))) }
}

struct Roster {
    ports: Vec<Option<Endpoint>>,
    ready: u128,
    polling: bool,
    base_busy: bool,
    retrying: bool,
    cursor: usize,
    floor: u64,
}

impl Roster {
    fn pick(&mut self, lane: Lane) -> (usize, Arc<OwnedFd>, u64) {
        // Bounded by actual readiness, independent of the number of idle
        // registrations. Rotate ties, including ports of the same Pool.
        let mut scan = self.ready.rotate_right(self.cursor as u32);
        let mut best = None;
        let mut best_price = u64::MAX;
        let mut best_base = self.floor;
        let clock = &self.ports[self.ready.trailing_zeros() as usize].as_ref().expect("ready port").account.owner.clock;
        let floor = clock.0.load(Ordering::Relaxed).saturating_sub(HOST_DEBT_WINDOW);
        while scan != 0 {
            let i = (self.cursor + scan.trailing_zeros() as usize) % MAX_LANE_SLOTS;
            let port = self.ports[i].as_ref().expect("armed host port");
            let base = self.floor.max(port.account.settled.load(Ordering::Relaxed));
            let price = base.saturating_add(port.account.owner.pressure(floor));
            if best.is_none() || price < best_price {
                best = Some(i);
                best_price = price;
                best_base = base;
                if price == self.floor { break; }
            }
            scan &= scan - 1;
        }
        let index = best.expect("nonempty host ready set");
        self.ready &= !(1u128 << index);
        self.cursor = (index + 1) % MAX_LANE_SLOTS;
        // Never advance the shared floor with refundable running cost.
        // An idle or newly registered import still starts at least here.
        self.floor = best_base;
        let port = self.ports[index].as_ref().expect("selected host port");
        port.account.settled.store(best_base, Ordering::Relaxed);
        port.account.running.fetch_add(1, Ordering::Relaxed);
        port.account.owner.running.fetch_add(running_cost(lane), Ordering::Relaxed);
        (index, Arc::clone(&port.socket), port.next)
    }

    fn settle(&self, index: usize, lane: Lane, units: u64) {
        let account = &self.ports[index].as_ref().expect("dispatched host port").account;
        let left = account.running.fetch_sub(1, Ordering::Relaxed);
        debug_assert!(left > 0);
        let settled = account.settled.load(Ordering::Relaxed);
        account.settled.store(settled.saturating_add(units), Ordering::Relaxed);
        account.owner.settle(units, running_cost(lane));
    }
}

const _: () = assert!(MAX_LANE_SLOTS == u128::BITS as usize);

struct Queue {
    lane: Lane,
    ready: ReadySet,
    budget: WorkerBudget,
    // One shot disables a port until its worker returns or closes it.
    // Occupied-but-dispatched rows still count towards the host bound.
    roster: Mutex<Roster>,
    runnable: Condvar,
    in_use: AtomicU64,
}

impl Queue {
    fn new(lane: Lane, budget: WorkerBudget) -> io::Result<Self> {
        Ok(Self {
            lane, budget, ready: ReadySet::new()?,
            roster: Mutex::new(Roster {
                ports: Vec::with_capacity(MAX_LANE_SLOTS),
                ready: 0, polling: false, base_busy: false, retrying: false, cursor: 0, floor: 0,
            }),
            runnable: Condvar::new(),
            in_use: AtomicU64::new(0),
        })
    }

    fn start(lane: Lane, workers: usize, budget: WorkerBudget) -> io::Result<Arc<Self>> {
        let queue = Arc::new(Self::new(lane, budget)?);
        for _ in 0..workers {
            let queue = queue.clone();
            thread::Builder::new().name(format!("tidefs-{lane:?}")).spawn(move || {
                // An unwinding worker cannot release its port or be replaced.
                // No state is ever reused: any panic terminates the provider.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| queue.run())).is_err() {
                    std::process::abort();
                }
            })?;
        }
        Ok(queue)
    }

    fn install(&self, roster: &mut Roster, socket: Arc<OwnedFd>, account: Arc<ServiceAccount>) -> io::Result<()> {
        let ports = &mut roster.ports;
        let index = ports.iter().position(Option::is_none).unwrap_or(ports.len());
        if index >= MAX_LANE_SLOTS { return Err(io::ErrorKind::WouldBlock.into()); }
        self.ready.arm(socket.as_fd(), index as u64, true)?;
        let port = Some(Endpoint { socket, next: 1, account });
        if index == ports.len() { ports.push(port); } else { ports[index] = port; }
        self.in_use.fetch_add(1, Ordering::Release);
        Ok(())
    }

    fn take(&self) -> (usize, Arc<OwnedFd>, u64, Option<WorkerPermit>, bool) {
        let mut roster = self.roster.lock().unwrap();
        let debit = loop {
            if roster.ready == 0 {
                if roster.polling {
                    roster = self.runnable.wait(roster).unwrap();
                } else {
                    roster.polling = true;
                    drop(roster);
                    let mask = self.ready.take_mask(true).expect("lost host readiness queue");
                    roster = self.roster.lock().unwrap();
                    roster.polling = false;
                    roster.ready |= mask;
                    self.runnable.notify_one();
                }
                continue;
            }
            // Per-import port zero is not a free worker. There is one
            // base execution per host lane; all other simultaneous work
            // competes with primitives and other lanes for node slots.
            if !roster.base_busy {
                roster.base_busy = true;
                break None;
            }
            if roster.retrying {
                roster = self.runnable.wait(roster).unwrap();
            } else if let Some(extra) = self.budget.try_reserve(1) {
                break Some(extra);
            } else {
                // A different process can release a roster lock without
                // notifying this queue. Only one waiter retries and only
                // while there is runnable work above the base service.
                roster.retrying = true;
                roster = self.runnable.wait_timeout(roster, Duration::from_millis(2)).unwrap().0;
                roster.retrying = false;
            }
        };
        if roster.ready.count_ones() > 1 { self.runnable.notify_one(); }
        let (index, socket, sequence) = roster.pick(self.lane);
        let cancelled = roster.ports[index].as_ref().expect("selected host port")
            .account.owner.cancelled.load(Ordering::Acquire);
        (index, socket, sequence, debit, cancelled)
    }

    fn run(&self) {
        loop {
            let (index, socket, sequence, debit, cancelled) = self.take();
            let result = if cancelled { Err(io::ErrorKind::ConnectionAborted.into()) }
                else { execute(self.lane, socket.as_fd(), sequence) };
            let base = debit.is_none();
            // execute has consumed the loan and attempted the terminal
            // send even if its owner disconnected during member I/O.
            drop(debit);
            let mut roster = self.roster.lock().unwrap();
            if base { roster.base_busy = false; }
            if roster.ready != 0 { self.runnable.notify_one(); }
            // Replace the provisional price exactly once after the loan is
            // gone. A lost terminal send cannot erase work already tried.
            let units = if cancelled { 0 } else { result.as_ref().map_or(1, |terminal| terminal.work.units()) };
            roster.settle(index, self.lane, units);
            let port = roster.ports[index].as_mut().expect("registered host port");
            if result.is_ok_and(|terminal| terminal.replied) {
                if sequence < u64::MAX && self.ready.arm(port.socket.as_fd(), index as u64, false).is_ok() {
                    port.next += 1;
                    // A saturated lane must notice another Pool before
                    // emptying the old owner's entire batch. Never poll
                    // twice on the isolated request path.
                    if roster.ready != 0 && !roster.polling {
                        roster.ready |= self.ready.take_mask(false).expect("lost ready host port");
                    }
                    continue;
                }
            }
            roster.ports[index] = None;
            self.in_use.fetch_sub(1, Ordering::Release);
        }
    }
}

struct SlotPair {
    lane: Lane,
    client: OwnedFd,
    provider: Arc<OwnedFd>,
}

/// The listener alone owns pending reservations. No endpoint goes into
/// epoll until every descriptor has been transferred successfully.
struct Admission {
    stream: UnixStream,
    deadline: Instant,
    request: [u8; REGISTRATION],
    filled: usize,
    count: Option<usize>,
    endpoints: Vec<SlotPair>,
    sent: usize,
    capacity: Vec<File>,
    refusing: bool,
}

impl Admission {
    fn new(stream: UnixStream, deadline: Instant) -> io::Result<Self> {
        authenticate(&stream)?;
        Self::authenticated(stream, deadline)
    }

    fn authenticated(stream: UnixStream, deadline: Instant) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self { stream, deadline, request: [0; REGISTRATION], filled: 0,
            count: None, endpoints: Vec::new(), sent: 0, capacity: Vec::new(), refusing: false })
    }

    fn interest(&self) -> PollFlags {
        if self.count.is_some() || self.refusing { PollFlags::OUT } else { PollFlags::IN }
    }

    fn advance(&mut self, lanes: &[Arc<Queue>], reserved: &mut [usize; LANES.len()], clock: &Arc<ServiceClock>, bank: &capacity::Capacity) -> io::Result<bool> {
        remaining(self.deadline)?;
        if self.count.is_none() && !self.refusing {
            while self.filled < REGISTRATION {
                match self.stream.read(&mut self.request[self.filled..]) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(n) => self.filled += n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => remaining(self.deadline).map(|_| ())?,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                    Err(error) => return Err(error),
                }
            }
            self.refusing = !self.reserve_response(lanes, reserved, bank)?;
        }
        if self.refusing {
            remaining(self.deadline)?;
            // No slot was reserved and no right was sent. The listener
            // drops the stream immediately after this one-byte response.
            return match send(self.stream.as_fd(), &[CAPACITY_REFUSED], &[], SendFlags::DONTWAIT) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
                Err(error) => Err(error),
            };
        }
        while let Some(pair) = self.endpoints.get(self.sent) {
            remaining(self.deadline)?;
            // The one Rebalance port is last. A partial response cannot
            // lend capacity in advance of the complete set of endpoints.
            let mut rights = [pair.client.as_fd(); 4];
            let mut len = 1;
            if pair.lane == Lane::Rebalance {
                for token in &self.capacity { rights[len] = token.as_fd(); len += 1; }
            }
            match send(self.stream.as_fd(), &[pair.lane as u8], &rights[..len], SendFlags::DONTWAIT) {
                Ok(()) => self.sent += 1,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        // The entire response has been sent within admission. Install it
        // now; a late clock sample must not invalidate an accepted grant.
        self.publish(lanes, clock)?;
        Ok(true)
    }

    fn reserve_response(&mut self, lanes: &[Arc<Queue>], reserved: &mut [usize; LANES.len()], bank: &capacity::Capacity) -> io::Result<bool> {
        let count = usize::from(self.request[4] & !REQUIRED_FEATURES);
        if self.request != contract(count)? { return Err(invalid("unknown host I/O registration")); }
        if lanes.iter().any(|q| q.in_use.load(Ordering::Acquire) as usize
            + reserved[q.lane as usize] + width(q.lane, count) > MAX_LANE_SLOTS)
        { return Ok(false); }
        let Some(capacity) = bank.take(count)? else { return Ok(false); };
        self.capacity = capacity;
        for lane in LANES { reserved[lane as usize] += width(lane, count); }
        self.count = Some(count);
        for lane in LANES {
            for _ in 0..width(lane, count) {
                let (client, socket) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET,
                    SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
                self.endpoints.push(SlotPair { lane, client, provider: Arc::new(socket) });
            }
        }
        Ok(true)
    }

    fn publish(&mut self, lanes: &[Arc<Queue>], clock: &Arc<ServiceClock>) -> io::Result<()> {
        let owner = Arc::new(ImportAccount { _capacity: std::mem::take(&mut self.capacity),
            ..ImportAccount::new(Arc::clone(clock)) });
        let accounts: [_; LANES.len()] = std::array::from_fn(|_| Arc::new(ServiceAccount::new(Arc::clone(&owner))));
        let mut rosters: Vec<_> = lanes.iter().map(|queue| queue.roster.lock().unwrap()).collect();
        for pair in &self.endpoints {
            let i = pair.lane as usize;
            if let Err(error) = lanes[i].install(&mut rosters[i], Arc::clone(&pair.provider), Arc::clone(&accounts[i])) {
                // An epoll resource failure after the full wire transfer
                // closes the whole grant, never a usable subset. A row
                // already exposed to epoll is retired by its own worker;
                // don't recycle its readiness bit beneath an active poll.
                owner.cancelled.store(true, Ordering::Release);
                for sent in &self.endpoints {
                    let _ = rustix::net::shutdown(sent.provider.as_fd(), rustix::net::Shutdown::Both);
                }
                return Err(error);
            }
        }
        Ok(())
    }

    fn release(self, reserved: &mut [usize; LANES.len()]) {
        if let Some(count) = self.count {
            for lane in LANES { reserved[lane as usize] -= width(lane, count); }
        }
    }
}

/// Private re-exec entry point. The directory lock outlives every endpoint.
/// No externally supplied paths, startup commands or Pool authority.
pub fn serve() -> io::Result<()> {
    private_directory()?;
    let lock = File::open(DIRECTORY)?;
    match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    match fs::symlink_metadata(LISTENER) {
        Ok(meta) if meta.uid() == 0 && meta.file_type().is_socket() => fs::remove_file(LISTENER)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(invalid("unexpected host I/O endpoint")),
    }
    let cpus = thread::available_parallelism().map_or(1, usize::from);
    // Also bound the sum of additional workers on an unconfigured host.
    // A configured node roster can reduce this ceiling across processes.
    let extra = cpus.saturating_sub(1).min(usize::from(WorkerBudget::MAX_WORKERS));
    let budget = WorkerBudget::for_mounted(Some(extra as u8));
    let workers = budget.limit(cpus.div_ceil(2)).clamp(1, MAX_PORTS);
    // There is exactly one protected selector *port* per Pool. Different
    // Pools can make progress together up to the host's barrier width.
    let lanes = LANES.into_iter().map(|lane| Queue::start(lane,
        if lane == Lane::Barrier { workers } else { width(lane, workers) }, budget.clone()))
        .collect::<io::Result<Vec<_>>>()?;
    let bank = capacity::Capacity::open(lock.try_clone()?)?;
    let listener = UnixListener::bind(LISTENER)?;
    listener.set_nonblocking(true)?;
    drive_registrations(&listener, &lanes, &Arc::new(ServiceClock::default()), &bank)
}

fn drive_registrations(listener: &UnixListener, lanes: &[Arc<Queue>], clock: &Arc<ServiceClock>, bank: &capacity::Capacity) -> io::Result<()> {
    let mut pending = Vec::<Admission>::with_capacity(MAX_PENDING_ADMISSIONS);
    let mut reserved = [0; LANES.len()];
    loop {
        let now = Instant::now();
        let sleep = pending.iter().map(|job| job.deadline.saturating_duration_since(now)).min()
            .unwrap_or(Duration::from_secs(15));
        let timeout = Timespec { tv_sec: sleep.as_secs() as _, tv_nsec: sleep.subsec_nanos() as _ };
        let mut fds = Vec::with_capacity(MAX_PENDING_ADMISSIONS + 1);
        fds.push(PollFd::new(listener, if pending.len() < MAX_PENDING_ADMISSIONS { PollFlags::IN } else { PollFlags::empty() }));
        fds.extend(pending.iter().map(|job| PollFd::new(&job.stream, job.interest())));
        let ready = match poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(0) if pending.is_empty() && lanes.iter().all(|q| q.in_use.load(Ordering::Acquire) == 0) => return Ok(()),
            Ok(_) => fds.iter().map(|fd| fd.revents()).collect::<Vec<_>>(),
        };
        drop(fds);
        // Reverse traversal keeps the readiness-to-stream association
        // intact while expired, disjoint or failed transactions disappear.
        for i in (0..pending.len()).rev() {
            let events = ready[i + 1];
            let complete = if Instant::now() >= pending[i].deadline
                || events.intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL) { true }
            else if events.intersects(pending[i].interest()) {
                !matches!(pending[i].advance(lanes, &mut reserved, clock, bank), Ok(false))
            } else { false };
            if complete { pending.swap_remove(i).release(&mut reserved); }
        }
        if ready[0].contains(PollFlags::IN) && pending.len() < MAX_PENDING_ADMISSIONS {
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Ok(job) = Admission::new(stream, Instant::now() + STARTUP) { pending.push(job); }
                }
                Err(error) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => (),
                Err(error) => return Err(error),
            }
        }
    }
}

struct Terminal {
    work: Work,
    replied: bool,
}

/// Exercise the public collector's terminal decoding without exhausting
/// the host filesystem. All other barriers use the real worker executor.
#[cfg(test)]
pub(crate) fn prefix_refusal_fixture(steps: u64, fail_at: u64, proved: bool)
    -> (HostIo, thread::JoinHandle<OwnedFd>)
{
    let (socket, peer) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None).unwrap();
    let mut ports = std::array::from_fn(|_| Vec::new());
    ports[Lane::Barrier as usize].push(Port { socket, busy: AtomicBool::new(false),
        next: AtomicU64::new(1), other: AtomicU64::new(0), members: AtomicU64::new(0) });
    let host = HostIo::from_registration(Image::empty().unwrap(), 0, ports, WorkerBudget::new(Some(0)), Vec::new());
    let worker = thread::spawn(move || {
        let timeout = Timespec { tv_sec: 5, tv_nsec: 0 };
        for sequence in 1..=steps {
            let mut fds = [PollFd::new(&peer, PollFlags::IN)];
            assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
            if sequence != fail_at {
                assert!(execute(Lane::Barrier, peer.as_fd(), sequence).unwrap().replied);
                continue;
            }
            let mut packet = [0; REQUEST];
            let (len, rights) = receive_packet(peer.as_fd(), &mut packet, RecvFlags::DONTWAIT).unwrap();
            assert_eq!(len, REQUEST);
            assert_eq!(&packet[..4], &MAGIC);
            assert_eq!(packet[4], Op::Sync as u8);
            assert_eq!(&packet[8..16], &sequence.to_le_bytes());
            // Same errno in both cases; only the proof bit makes it safe.
            drop(rights);
            let mut reply = [0; REPLY];
            reply[..8].copy_from_slice(&sequence.to_le_bytes());
            reply[8..12].copy_from_slice(&rustix::io::Errno::NOSPC.raw_os_error().to_le_bytes());
            reply[12] = Op::Sync as u8;
            reply[14] = u8::from(proved);
            send(peer.as_fd(), &reply, &[], SendFlags::DONTWAIT).unwrap();
        }
        peer
    });
    (host, worker)
}

fn execute(lane: Lane, socket: BorrowedFd<'_>, sequence: u64) -> io::Result<Terminal> {
    let mut request = [0; REQUEST + RELOCATE_METADATA];
    let (length, rights) = receive_packet(socket, &mut request, RecvFlags::DONTWAIT)?;
    if length < REQUEST { return Err(invalid("short I/O offer")); }
    let (packet, extra) = request.split_at(REQUEST);
    if packet[..4] != MAGIC || packet[5..8] != [0; 3] || packet[8..16] != sequence.to_le_bytes() {
        return Err(invalid("stale I/O offer"));
    }
    let op = OPERATIONS.into_iter().find(|op| *op as u8 == packet[4] && lane.allows(*op))
        .ok_or_else(|| invalid("unrecognized lane operation"))?;
    let extra = &extra[..length - REQUEST];
    let metadata = match (op, extra.len()) {
        (Op::Relocate, RELOCATE_METADATA) => Some(extra.try_into().expect("fixed relocation metadata")),
        (Op::Observe, observation::WIRE) => None,
        (Op::Relocate | Op::Observe, _) | (_, 1..) => return Err(invalid("wrong operation packet length")),
        (_, 0) => None,
    };
    let mut ranges = [(0, 0); 2];
    for (range, row) in ranges.iter_mut().zip(packet[16..].chunks_exact(12)) {
        *range = (u64::from_le_bytes(row[..8].try_into().unwrap()),
            u32::from_le_bytes(row[8..].try_into().unwrap()) as usize);
    }
    let mut reply = [0; REPLY];
    reply[..8].copy_from_slice(&sequence.to_le_bytes());
    reply[12] = packet[4];
    // No charge for lengths the executor never uses. A lost terminal
    // send still settles the work this worker already attempted.
    let mut work = Work::default();
    let result = operation_length(lane, op, ranges).and_then(|len| {
        if op == Op::Observe {
            return observation::execute(rights, extra, len, &mut work).map(Some);
        }
        perform(op, ranges, rights, metadata, &mut reply, &mut work).map(|()| None)
    });
    // Consume every lent descriptor before replying. Even a failed write
    // is terminal only after the provider can no longer touch those bytes.
    let image = result.unwrap_or_else(|error| {
        let errno = error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error());
        reply[8..12].copy_from_slice(&errno.to_le_bytes());
        reply[13] = 0;
        reply[16..].fill(0);
        None
    });
    let output = image.as_ref().map(|bytes| bytes.file().as_fd());
    let replied = send(socket, &reply, output.as_slice(), SendFlags::DONTWAIT).is_ok();
    Ok(Terminal { work, replied })
}

fn perform(op: Op, ranges: [(u64, usize); 2], rights: [Option<OwnedFd>; 4],
    metadata: Option<&[u8; RELOCATE_METADATA]>, reply: &mut [u8; REPLY], work: &mut Work) -> io::Result<()>
{
    let [Some(_claim), Some(first), second, prior] = rights else {
        return Err(invalid("missing I/O claim"));
    };
    let (offset, len) = ranges[0];
    if prior.is_some() != (op == Op::Sync && ranges[1].1 > 0)
        || second.is_some() != matches!(op, Op::Read | Op::WideRead | Op::Window | Op::Install | Op::Relocate | Op::Sync)
    {
        return Err(invalid("inconsistent I/O operation"));
    }
    if op == Op::Prepare {
        let image = Image::open(first.into(), len)?;
        // One plus the offset of a nonzero byte. Zero asserts that all
        // bytes are zero, never that a hole is legal for this file.
        const _: () = assert!(MAX_IMAGE < (1 << 24));
        let witness = image.iter().position(|&b| b != 0).map_or(0, |i| i as u32 + 1);
        work.attempt(len + if witness == 0 { len } else { witness as usize });
        reply[13..16].copy_from_slice(&witness.to_le_bytes()[..3]);
        reply[16..].copy_from_slice(blake3::hash(&image).as_bytes());
        return Ok(());
    }
    let member = File::from(first);
    if op == Op::Assemble {
        use rustix::fs::{fcntl_get_seals, SealFlags};
        let seals = fcntl_get_seals(&member)?;
        if !seals.contains(SealFlags::WRITE | SealFlags::SHRINK)
            || seals.intersects(SealFlags::SEAL | SealFlags::GROW)
            || member.metadata()?.len() > len as u64
        { return Err(invalid("unprotected sparse reply")); }
        // Account the serviced interval once, including sparse output.
        // It competes in the same READ queue as a verified window.
        work.attempt(len);
        member.set_len(len as u64)?;
        return Image::seal(&member);
    }
    if op == Op::Window && !Image::is_immutable(&member)? {
        return Err(invalid("unsealed cache window"));
    }
    let meta = member.metadata()?;
    if op == Op::Window {
        // Unlike a member descriptor, a resident memfd can have RDWR open
        // flags. An immutable kernel seal, not a caller tag, authorizes it.
        if !meta.is_file() || offset + len as u64 > meta.len() {
            return Err(invalid("out-of-range cache window"));
        }
        let output = second.ok_or_else(|| invalid("missing cache reply credit"))?;
        return read_member(&member, output.into(), ranges, work);
    }
    let member_ranges = match op {
        Op::Sync => &ranges[1..],
        Op::Relocate => &ranges[..1], // second row addresses the sealed input, not the member
        _ => &ranges[..],
    };
    validate_member(&member, &meta, matches!(op, Op::Read | Op::WideRead))?;
    if meta.is_file() && member_ranges.iter().any(|&(offset, n)| offset + n as u64 > meta.len()) {
        return Err(invalid("operation outside member descriptor"));
    }
    match (op, second) {
        (Op::Sync, Some(plan)) => {
            let plan = Image::open(plan.into(), len)?;
            let prior = prior.map(|fd| Image::open(fd.into(), ranges[1].1)).transpose()?;
            let limit = if meta.is_file() {
                meta.len()
            } else {
                let size = tidefs_pool_scan::retained_block_capacity_bytes(&member)?;
                if ranges[1].0 + ranges[1].1 as u64 > size {
                    return Err(invalid("barrier body outside block member"));
                }
                size
            };
            let mut refused = false;
            let result = barrier::execute(&member, limit, &plan, prior.as_deref().map(|bytes| (ranges[1].0, bytes)), &mut refused, work);
            reply[14] = u8::from(refused && meta.is_file() && result.as_ref().is_err_and(|e| {
                e.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error())
            }));
            result
        }
        (Op::Install, Some(input)) => {
            let image = Image::open(input.into(), len)?;
            work.attempt(len);
            if member.write_at(&image, offset)? != len { return Err(io::ErrorKind::WriteZero.into()); }
            Ok(())
        }
        (Op::Relocate, Some(input)) => {
            let tags = metadata.ok_or_else(|| invalid("missing relocation frame tags"))?;
            let image = Image::open(input.into(), len)?;
            let (start, body_len) = ranges[1];
            let start = start as usize; // operation_length requires the fixed header size
            let body = image.get(start..start + body_len).ok_or_else(|| invalid("missing relocation payload"))?;
            let parts = crate::store::EncodedRecordFrame::relocation_slices(tags, body, offset)?;
            #[cfg(test)]
            let parts = if SHORT_RELOCATION.replace(false) { &parts[..1] } else { &parts[..] };
            work.attempt(parts.iter().map(|part| part.len()).sum());
            let written = rustix::io::pwritev(&member, &parts[..], offset)?;
            if written != len {
                reply[14] = 1; // only actual short completion receives a recoverable mark
                return Err(io::ErrorKind::WriteZero.into());
            }
            Ok(())
        }
        (Op::Read | Op::WideRead, Some(output)) => read_member(&member, output.into(), ranges, work),
        _ => Err(invalid("unsupported member operation")),
    }
}

pub(super) fn validate_member(member: &File, meta: &fs::Metadata, read_only: bool) -> io::Result<()> {
    let flags = fcntl_getfl(member)?;
    if !(meta.is_file() || meta.file_type().is_block_device())
        || flags.intersects(OFlags::APPEND | OFlags::PATH | OFlags::DIRECT)
        || read_only && flags.intersects(OFlags::WRONLY | OFlags::RDWR)
        || !read_only && !flags.intersects(OFlags::WRONLY | OFlags::RDWR)
    { return Err(invalid("operation outside member descriptor")); }
    Ok(())
}

fn read_member(member: &File, output: File, ranges: [(u64, usize); 2], work: &mut Work) -> io::Result<()> {
    let meta = output.metadata()?;
    let flags = fcntl_getfl(&output)?;
    if !meta.is_file() || meta.len() != 0 || !flags.intersects(OFlags::WRONLY | OFlags::RDWR)
        || flags.intersects(OFlags::APPEND | OFlags::PATH | OFlags::DIRECT)
        || !rustix::fs::fcntl_get_seals(&output)?.is_empty()
    {
        return Err(invalid("expected fresh read image"));
    }
    let (reader, writer) = pipe_with(PipeFlags::CLOEXEC)?;
    let mut destination = 0;
    for (mut offset, mut left) in ranges {
        while left > 0 {
            let count = match splice(member, Some(&mut offset), &writer, None, left, SpliceFlags::empty()) {
                Ok(count) => count,
                Err(error) => { work.attempt(left); return Err(error.into()); }
            };
            work.attempt(count);
            if count == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
            let mut buffered = count;
            while buffered != 0 {
                let moved = splice(&reader, None, &output, Some(&mut destination), buffered, SpliceFlags::empty())?;
                if moved == 0 { return Err(io::ErrorKind::WriteZero.into()); }
                buffered -= moved;
            }
            left -= count;
        }
    }
    Image::seal(&output)
}

#[cfg(test)]
#[test]
fn reject_registration_before_lending_a_slot() {
    // Hand the import the very same socket twice under different lane
    // names. No member rights, global listener or background thread.
    let (client, server) = UnixStream::pair().unwrap();
    let (borrowed, _peer) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None).unwrap();
    for lane in [Lane::Read, Lane::Write] {
        send(server.as_fd(), &[lane as u8], &[borrowed.as_fd()], SendFlags::empty()).unwrap();
    }
    server.shutdown(std::net::Shutdown::Write).unwrap();
    let error = register_with(client, 1, Instant::now() + STARTUP).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "duplicate host endpoint");
    let mut request = [0; REGISTRATION];
    (&server).read_exact(&mut request).unwrap();
    assert_eq!(request, contract(1).unwrap());
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    fn lanes() -> Vec<Arc<Queue>> {
        LANES.into_iter().map(|lane| Arc::new(Queue::new(lane, WorkerBudget::new(Some(0))).unwrap())).collect()
    }

    // Exercise the real nonblocking grant writer, ancillary receiver and
    // exact client parser; the test controls when the provider rosters die.
    fn exchange(queues: &[Arc<Queue>], bank: &capacity::Capacity, count: usize) -> Option<Registration> {
        exchange_with_loss(queues, bank, count, None).unwrap()
    }

    fn exchange_with_loss(queues: &[Arc<Queue>], bank: &capacity::Capacity, count: usize,
        cut: Option<Lane>) -> io::Result<Option<Registration>> {
        let deadline = Instant::now() + STARTUP;
        let (client, server) = UnixStream::pair().unwrap();
        thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let mut pending = Admission::authenticated(server, deadline).unwrap();
                let mut reserved = [0; LANES.len()];
                let clock = Arc::new(ServiceClock::default());
                while !pending.advance(queues, &mut reserved, &clock, bank).unwrap() {
                    let wait = remaining(deadline).unwrap();
                    let timeout = Timespec { tv_sec: wait.as_secs() as _, tv_nsec: wait.subsec_nanos() as _ };
                    let mut fds = [PollFd::new(&pending.stream, pending.interest())];
                    assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
                }
                if let Some(lane) = cut {
                    let endpoint = pending.endpoints.iter().find(|pair| pair.lane == lane).unwrap();
                    rustix::net::shutdown(endpoint.provider.as_fd(), rustix::net::Shutdown::Both).unwrap();
                }
                pending.release(&mut reserved);
                assert_eq!(reserved, [0; LANES.len()]);
            });
            let result = register_with(client, count, deadline);
            worker.join().unwrap();
            result
        })
    }

    #[test]
    fn fully_sent_registration_with_a_lost_endpoint_is_not_exposed() {
        let root = tempfile::tempdir().unwrap();
        let bank = capacity::Capacity::open(File::open(root.path()).unwrap()).unwrap();
        for lane in [Lane::Barrier, Lane::WriteInput] {
            let error = exchange_with_loss(&lanes(), &bank, 1, Some(lane)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        }
        assert!(exchange(&lanes(), &bank, 1).is_some());
    }

    #[test]
    fn final_ancillary_grant_stays_locked_until_its_last_end_closes() {
        use std::os::unix::fs::PermissionsExt;
        for (count, units) in [(1, 2), (5, 2), (6, 3), (8, 3)] {
            for provider_first in [true, false] {
                let root = tempfile::tempdir().unwrap();
                let policy = root.path().join("transient-mib");
                fs::write(&policy, (units * 64).to_string()).unwrap();
                fs::set_permissions(&policy, fs::Permissions::from_mode(0o600)).unwrap();
                let bank = capacity::Capacity::open(File::open(root.path()).unwrap()).unwrap();
                let provider = lanes();
                let (_, ports, credits) = exchange(&provider, &bank, count).expect("first import fits");
                assert_eq!(credits.len(), units);
                assert!(exchange(&lanes(), &bank, count).is_none());
                if provider_first {
                    // A fresh provider bank cannot forget the live client's
                    // result space after the original provider goes away.
                    drop(provider);
                    let replacement = capacity::Capacity::open(File::open(root.path()).unwrap()).unwrap();
                    assert!(exchange(&lanes(), &replacement, count).is_none());
                    drop((ports, credits));
                } else {
                    // All owner descriptions are gone; the registered
                    // provider rows still own their original work debit.
                    drop((ports, credits));
                    assert!(exchange(&lanes(), &bank, count).is_none());
                    drop(provider);
                }
                assert!(exchange(&lanes(), &bank, count).is_some());
            }
        }
    }

    #[test]
    fn capacity_refusal_requires_the_initial_rightless_byte_and_eof() {
        for (endpoint_first, rights_on_refusal, trailing_data) in [
            (false, false, false), (true, false, false), (false, true, false), (false, false, true),
        ] {
            let deadline = Instant::now() + STARTUP;
            let (client, mut server) = UnixStream::pair().unwrap();
            let (endpoint, _peer) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None).unwrap();
            thread::scope(|scope| {
                let worker = scope.spawn(move || {
                    let mut request = [0; REGISTRATION];
                    server.read_exact(&mut request).unwrap();
                    assert_eq!(request, contract(1).unwrap());
                    if endpoint_first {
                        send(server.as_fd(), &[Lane::Read as u8], &[endpoint.as_fd()], SendFlags::empty()).unwrap();
                    }
                    let rights = [endpoint.as_fd()];
                    send(server.as_fd(), &[CAPACITY_REFUSED], if rights_on_refusal { &rights } else { &[] }, SendFlags::empty()).unwrap();
                    if trailing_data { server.write_all(&[0]).unwrap(); }
                });
                let result = register_with(client, 1, deadline);
                worker.join().unwrap();
                if endpoint_first || rights_on_refusal || trailing_data {
                    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
                } else {
                    assert!(result.unwrap().is_none());
                }
            });
        }
    }

    #[test]
    fn incomplete_registration_does_not_hold_a_healthy_import_off_the_lanes() {
        let lanes = lanes();
        let clock = Arc::new(ServiceClock::default());
        let root = tempfile::tempdir().unwrap();
        let bank = capacity::Capacity::open(File::open(root.path()).unwrap()).unwrap();
        let mut reserved = [0; LANES.len()];
        let deadline = Instant::now() + STARTUP;
        let (mut stalled, first) = UnixStream::pair().unwrap();
        let (mut healthy, second) = UnixStream::pair().unwrap();
        let mut first = Admission::authenticated(first, deadline).unwrap();
        let mut second = Admission::authenticated(second, deadline).unwrap();
        stalled.write_all(&contract(1).unwrap()[..1]).unwrap();
        assert!(!first.advance(&lanes, &mut reserved, &clock, &bank).unwrap());
        assert_eq!(reserved, [0; LANES.len()]);
        healthy.write_all(&contract(2).unwrap()).unwrap();
        assert!(second.advance(&lanes, &mut reserved, &clock, &bank).unwrap());
        second.release(&mut reserved);
        assert_eq!(reserved, [0; LANES.len()]);
        for lane in LANES {
            assert_eq!(lanes[lane as usize].in_use.load(Ordering::Acquire), width(lane, 2) as u64);
            for _ in 0..width(lane, 2) {
                let mut wire = [0];
                let rights = receive(healthy.as_fd(), &mut wire, RecvFlags::DONTWAIT).unwrap();
                assert_eq!(rights.iter().flatten().count(), if lane == Lane::Rebalance { 3 } else { 1 });
                assert_eq!(wire, [lane as u8]);
            }
        }
        assert_eq!(first.filled, 1);
        assert!(!first.advance(&lanes, &mut reserved, &clock, &bank).unwrap());
    }

    #[test]
    fn expired_partial_response_releases_all_capacity_without_lane_workers() {
        let lanes = lanes();
        let clock = Arc::new(ServiceClock::default());
        let root = tempfile::tempdir().unwrap();
        let bank = capacity::Capacity::open(File::open(root.path()).unwrap()).unwrap();
        let mut reserved = [0; LANES.len()];
        let (client, server) = UnixStream::pair().unwrap();
        let mut job = Admission::authenticated(server, Instant::now() + STARTUP).unwrap();
        job.request = contract(2).unwrap();
        assert!(job.reserve_response(&lanes, &mut reserved, &bank).unwrap());
        let first = &job.endpoints[0];
        send(job.stream.as_fd(), &[first.lane as u8], &[first.client.as_fd()], SendFlags::DONTWAIT).unwrap();
        job.sent = 1;
        job.deadline = Instant::now();
        assert_eq!(job.advance(&lanes, &mut reserved, &clock, &bank).unwrap_err().kind(), io::ErrorKind::TimedOut);
        job.release(&mut reserved);
        assert_eq!(reserved, [0; LANES.len()]);
        assert!(lanes.iter().all(|q| q.in_use.load(Ordering::Acquire) == 0));
        let mut wire = [0];
        let [Some(orphan), None, None, None] = receive(client.as_fd(), &mut wire, RecvFlags::DONTWAIT).unwrap()
            else { panic!("expected one transferred client endpoint"); };
        let mut fds = [PollFd::new(&orphan, PollFlags::IN)];
        let zero = Timespec { tv_sec: 0, tv_nsec: 0 };
        assert_eq!(poll(&mut fds, Some(&zero)).unwrap(), 1);
        assert!(fds[0].revents().contains(PollFlags::HUP));
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    #[test]
    fn protected_observation_owns_one_immutable_reply_and_cannot_lend_write_access() {
        let (host, mut peers) = endpoints();
        let peer = peers[Lane::Barrier as usize].take().unwrap();
        let member = tempfile::NamedTempFile::new().unwrap();
        member.as_file().write_all_at(b"alpha...beta", 0).unwrap();
        let reader = File::open(member.path()).unwrap();
        let request = |member| {
            let mut rows = MemberReads::new();
            rows.push((8, 4), false).unwrap();
            rows.push((0, 5), false).unwrap();
            rows.post(host.reserve(Lane::Barrier).unwrap().unwrap(), member).unwrap()
        };
        let mut first = request(&reader);
        assert!(execute(Lane::Barrier, peer.as_fd(), 1).unwrap().replied);
        let Some(Completion::Read(bytes)) = first.poll().unwrap() else { panic!("lost image"); };
        assert_eq!(&*bytes, b"betaalpha");
        assert!(bytes.file().write_at(b"!", 0).is_err());
        first.retain_observation(bytes).unwrap();
        assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        assert!(first.continue_barrier().is_err());
        let mut second = request(member.as_file());
        assert!(execute(Lane::Barrier, peer.as_fd(), 2).unwrap().replied);
        assert!(second.poll().is_err() && second.reported_failure() && !host.lost());
    }

    #[test]
    fn observation_refuses_missing_writable_or_wrong_length_return() {
        for fault in 0..3 {
            let (host, mut peers) = endpoints();
            let peer = peers[Lane::Barrier as usize].take().unwrap();
            let mut rows = MemberReads::new();
            rows.push((0, 9), false).unwrap();
            let mut pending = rows.post(host.reserve(Lane::Barrier).unwrap().unwrap(), &File::open("/dev/null").unwrap()).unwrap();
            let mut request = [0; REQUEST + observation::WIRE];
            drop(receive(peer.as_fd(), &mut request, RecvFlags::DONTWAIT).unwrap());
            let mut reply = [0; REPLY];
            reply[..8].copy_from_slice(&request[8..16]);
            reply[12] = Op::Observe as u8;
            let output = Image::empty().unwrap();
            output.set_len(if fault == 2 { 10 } else { 9 }).unwrap();
            if fault == 2 { Image::seal(&output).unwrap(); }
            let rights = (fault != 0).then_some(output.as_fd());
            send(peer.as_fd(), &reply, rights.as_slice(), SendFlags::DONTWAIT).unwrap();
            assert!(pending.poll().is_err() && host.lost());
        }
    }

    fn endpoint(account: &Arc<ServiceAccount>) -> (Option<Endpoint>, OwnedFd) {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (client, socket) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None).unwrap();
        (Some(Endpoint { socket: Arc::new(socket), next: 1, account: Arc::clone(account) }), client)
    }

    fn post_read(client: &OwnedFd, member: &File, len: u32, sequence: u64) -> File {
        let mut request = [0; REQUEST];
        request[..4].copy_from_slice(&MAGIC);
        request[4] = Op::Read as u8;
        request[8..16].copy_from_slice(&sequence.to_le_bytes());
        request[24..28].copy_from_slice(&len.to_le_bytes());
        let claim = Image::empty().unwrap();
        let output = Image::empty().unwrap();
        send(client.as_fd(), &request, &[claim.as_fd(), member.as_fd(), output.as_fd()], SendFlags::DONTWAIT).unwrap();
        output
    }

    fn finish(roster: &mut Roster, (index, socket, sequence): (usize, Arc<OwnedFd>, u64), client: &OwnedFd,
        bytes: u64) -> i32
    {
        let terminal = execute(Lane::Read, socket.as_fd(), sequence).unwrap();
        assert!(terminal.replied);
        assert_eq!(terminal.work.bytes, bytes);
        roster.settle(index, Lane::Read, terminal.work.units());
        roster.ports[index].as_mut().unwrap().next += 1;
        let mut reply = [0; REPLY];
        assert!(matches!(receive(client.as_fd(), &mut reply, RecvFlags::DONTWAIT).unwrap(), [None, None, None, None]));
        assert_eq!(&reply[..8], &sequence.to_le_bytes());
        assert_eq!(reply[12], Op::Read as u8);
        i32::from_le_bytes(reply[8..12].try_into().unwrap())
    }

    #[test]
    fn real_barrier_settles_repeated_passes_and_defers_the_same_imports_read() {
        let clock = Arc::new(ServiceClock::default());
        let owner = Arc::new(ImportAccount::new(Arc::clone(&clock)));
        let barrier_account = Arc::new(ServiceAccount::new(Arc::clone(&owner)));
        let read_account = Arc::new(ServiceAccount::new(owner));
        let peer = Arc::new(ServiceAccount::new(Arc::new(ImportAccount::new(clock))));
        let (barrier, client) = endpoint(&barrier_account);
        let mut barrier_queue = Roster { ports: vec![barrier], ready: 1, polling: false,
            base_busy: false, retrying: false, cursor: 0, floor: 0 };
        let mut ports = std::array::from_fn(|_| Vec::new());
        ports[Lane::Barrier as usize].push(Port { socket: client, busy: AtomicBool::new(false),
            next: AtomicU64::new(1), other: AtomicU64::new(0), members: AtomicU64::new(0) });
        let host = HostIo::from_registration(Image::empty().unwrap(), 0, ports, WorkerBudget::new(Some(0)), Vec::new());
        let member = tempfile::tempfile().unwrap();
        member.set_len(4096).unwrap();
        let zeros = [0; 64];
        let changed = [9; 64];
        let mut pending = barrier::Barrier::new(&[(0, &zeros)], &[(128, &changed)], &[(0, &zeros)]).unwrap()
            .post(host.reserve(Lane::Barrier).unwrap().unwrap(), &member, None).unwrap();
        let (index, socket, sequence) = barrier_queue.pick(Lane::Barrier);
        let terminal = execute(Lane::Barrier, socket.as_fd(), sequence).unwrap();
        assert!(terminal.replied);
        assert_eq!(terminal.work.bytes, 4 * zeros.len() as u64);
        assert_eq!(terminal.work.sync, DATA_SYNC_UNITS);
        assert!(terminal.work.units() <= running_cost(Lane::Barrier));
        barrier_queue.settle(index, Lane::Barrier, terminal.work.units());
        assert!(matches!(pending.poll().unwrap(), Some(Completion::Done)));
        let (same, _same_client) = endpoint(&read_account);
        let (other, _other_client) = endpoint(&peer);
        let mut read = Roster { ports: vec![same, other], ready: 3, polling: false,
            base_busy: false, retrying: false, cursor: 0, floor: 0 };
        assert_eq!(read.pick(Lane::Read).0, 1, "same owner's barrier work must carry across lanes");
        assert_eq!(read.floor, 0, "host pressure is not exported into lane floor");
    }

    #[test]
    fn running_large_read_prices_wide_import_without_limiting_its_width() {
        let wide = Arc::new(ServiceAccount::default());
        let peer = Arc::new(ServiceAccount::default());
        let (a0, a0_client) = endpoint(&wide);
        let (a1, a1_client) = endpoint(&wide);
        let (b, b_client) = endpoint(&peer);
        let mut roster = Roster { ports: vec![a0, a1, b], ready: 0, polling: false,
            base_busy: false, retrying: false, cursor: 0, floor: 0 };
        let backing = tempfile::NamedTempFile::new().unwrap();
        backing.as_file().set_len(MAX_IMAGE as u64).unwrap();
        let file = File::open(backing.path()).unwrap();

        let prior = post_read(&b_client, &file, COST_UNIT as u32, 1);
        roster.ready = 1 << 2;
        let selected = roster.pick(Lane::Read);
        assert_eq!(finish(&mut roster, selected, &b_client, COST_UNIT), 0);
        assert_eq!(prior.metadata().unwrap().len(), COST_UNIT);
        assert_eq!(peer.settled.load(Ordering::Relaxed), 2);

        let large = post_read(&a0_client, &file, MAX_IMAGE as u32, 1);
        roster.ready = 1;
        let held = roster.pick(Lane::Read); // leave the real request uncompleted
        assert_eq!(held.0, 0);
        assert_eq!(wide.running.load(Ordering::Relaxed), 1);
        assert_eq!(roster.floor, 0);

        let small = post_read(&a1_client, &file, 1, 1);
        let control = post_read(&b_client, &file, 1, 2);
        roster.ready = (1 << 1) | (1 << 2);
        let winner = roster.pick(Lane::Read);
        assert_eq!(winner.0, 2, "running wide request must count against its other port");
        assert_eq!(finish(&mut roster, winner, &b_client, 1), 0);
        assert_eq!(control.metadata().unwrap().len(), 1);
        assert_eq!(roster.floor, 2, "do not export the refundable charge into the floor");

        let remaining = roster.pick(Lane::Read);
        assert_eq!(remaining.0, 1, "no competing ready request: use the other port");
        assert_eq!(wide.running.load(Ordering::Relaxed), 2);
        assert_eq!(finish(&mut roster, remaining, &a1_client, 1), 0);
        assert_eq!(small.metadata().unwrap().len(), 1);
        assert_eq!(wide.running.load(Ordering::Relaxed), 1);
        assert_eq!(wide.settled.load(Ordering::Relaxed), 4);
        assert_eq!(finish(&mut roster, held, &a0_client, MAX_IMAGE as u64), 0);
        assert_eq!(large.metadata().unwrap().len(), MAX_IMAGE as u64);
        assert_eq!(wide.running.load(Ordering::Relaxed), 0);
        assert_eq!(wide.settled.load(Ordering::Relaxed), 4 + framed_cost(MAX_IMAGE as u64));

        let invalid = post_read(&b_client, &file, u32::MAX, 3);
        roster.ready = 1 << 2;
        let bad = roster.pick(Lane::Read);
        assert_eq!(finish(&mut roster, bad, &b_client, 0), rustix::io::Errno::IO.raw_os_error());
        assert_eq!(peer.running.load(Ordering::Relaxed), 0);
        assert_eq!(peer.settled.load(Ordering::Relaxed), 5, "invalid length costs only the dispatch");
        assert_eq!(invalid.metadata().unwrap().len(), 0);
    }
}

#[cfg(test)]
pub(super) mod relocate_tests {
    use super::*;
    use crate::record_wire::{RecordKind, RECORD_FORMAT_VERSION};
    use crate::store::{build_integrity_trailer_v2, checksum64, encode_footer, encode_header,
        encode_integrity_trailer_v2, RecordHeader};
    use crate::ObjectKey;

    /// Each row declares relocation-vs-read, member offset, and exact
    /// submitted bytes. A fault names the read step to refuse or damage.
    pub(crate) fn fixture(steps: Vec<(bool, u64, usize)>, short_at: Option<u64>, refuse_at: Option<u64>,
        damage: Option<(u64, File)>,
    ) -> (HostIo, thread::JoinHandle<(u64, TestPeers)>) {
        let (host, mut peers) = endpoints();
        let peer = peers[Lane::Rebalance as usize].take().unwrap();
        let worker = thread::spawn(move || {
            let timeout = Timespec { tv_sec: 10, tv_nsec: 0 };
            let mut bytes = 0;
            for (step, (write, offset, len)) in steps.into_iter().enumerate() {
                let sequence = step as u64 + 1;
                let mut fds = [PollFd::new(&peer, PollFlags::IN)];
                assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1, "missing admitted relocation step");
                let mut packet = [0; REQUEST + RELOCATE_METADATA];
                let (size, rights) = receive_packet(peer.as_fd(), &mut packet, RecvFlags::DONTWAIT | RecvFlags::PEEK).unwrap();
                drop(rights);
                let op = if write { Op::Relocate } else { Op::Read };
                assert_eq!(size, REQUEST + if write { RELOCATE_METADATA } else { 0 });
                assert_eq!(packet[4], op as u8);
                assert_eq!(&packet[8..16], &sequence.to_le_bytes());
                assert_eq!(&packet[16..24], &offset.to_le_bytes());
                assert_eq!(u32::from_le_bytes(packet[24..28].try_into().unwrap()) as usize, len);
                if refuse_at == Some(sequence) {
                    assert!(!write);
                    let (_, rights) = receive_packet(peer.as_fd(), &mut packet, RecvFlags::DONTWAIT).unwrap();
                    drop(rights);
                    let mut reply = [0; REPLY];
                    reply[..8].copy_from_slice(&sequence.to_le_bytes());
                    reply[8..12].copy_from_slice(&rustix::io::Errno::NOSPC.raw_os_error().to_le_bytes());
                    reply[12] = op as u8;
                    send(peer.as_fd(), &reply, &[], SendFlags::DONTWAIT).unwrap();
                    continue;
                }
                if let Some((at, file)) = &damage {
                    if *at == sequence {
                        assert!(!write);
                        let mut byte = [0];
                        file.read_exact_at(&mut byte, offset).unwrap();
                        file.write_all_at(&[byte[0] ^ 1], offset).unwrap();
                        file.sync_data().unwrap();
                    }
                }
                SHORT_RELOCATION.set(short_at == Some(sequence));
                let terminal = execute(Lane::Rebalance, peer.as_fd(), sequence).unwrap();
                assert!(terminal.replied);
                let charged = if short_at == Some(sequence) { RELOCATE_PAYLOAD_AT } else { len };
                assert_eq!(terminal.work.bytes, charged as u64);
                bytes += terminal.work.bytes;
            }
            peers[Lane::Rebalance as usize] = Some(peer);
            (bytes, peers)
        });
        (host, worker)
    }

    fn record(body: &[u8]) -> ([u8; RELOCATE_METADATA], Image, Vec<u8>) {
        let record = RecordHeader { format_version: RECORD_FORMAT_VERSION, raw_window_epoch: 0,
            raw_receipt_parent: None, raw_receipt_prepared: false, kind: RecordKind::Put, sequence: 4,
            key: ObjectKey::from_name(b"relocation test frame"), payload_len: body.len() as u64,
            payload_checksum: checksum64(body), compression_algorithm: 0 };
        let mut header = [0; RELOCATE_PAYLOAD_AT];
        encode_header(&mut header, record);
        let footer = encode_footer(record);
        let trailer = encode_integrity_trailer_v2(&build_integrity_trailer_v2(record, &header, body, &footer));
        let tags = [&header[..], &footer[..], &trailer[..]].concat().try_into().unwrap();
        let exact = [&header[..], body, &footer[..], &trailer[..]].concat();
        // Force source tags to differ; only its sealed payload is projected.
        let input = Image::initialize(exact.len(), |bytes| {
            bytes.fill(0xa6);
            bytes[RELOCATE_PAYLOAD_AT..RELOCATE_PAYLOAD_AT + body.len()].copy_from_slice(body);
            Ok(bytes.len())
        }).unwrap();
        (tags, input, exact)
    }

    #[test]
    fn relocation_batch_keeps_one_port_through_two_sources_and_a_short_mate() {
        let (host, mut peers) = endpoints();
        let peer = peers[Lane::Rebalance as usize].take().unwrap();
        let member = tempfile::NamedTempFile::new().unwrap();
        let writer = member.as_file();
        writer.set_len(4096).unwrap();
        let reader = File::open(member.path()).unwrap();
        let source_offsets = [32, 512];
        let destinations = [1024, 2048];
        let mut offer = host.reserve(Lane::Rebalance).unwrap().unwrap();
        for (i, body) in [b"first source".as_slice(), b"second source".as_slice()].into_iter().enumerate() {
            let (tags, _, exact) = record(body);
            writer.write_all_at(&exact, source_offsets[i]).unwrap();
            let read_sequence = 1 + 2 * i as u64;
            let mut read = offer.read(&reader, [(source_offsets[i], exact.len()), (0, 0)]).unwrap();
            assert!(execute(Lane::Rebalance, peer.as_fd(), read_sequence).unwrap().replied);
            let Some(Completion::Read(image)) = read.poll().unwrap() else { panic!("missing sealed source"); };
            assert_eq!(&image[..], exact.as_slice());
            offer = read.continue_rebalance().unwrap();
            assert!(host.reserve(Lane::Rebalance).unwrap().is_none());
            let mut copy = offer.relocate(writer, destinations[i], image,
                RELOCATE_PAYLOAD_AT..RELOCATE_PAYLOAD_AT + body.len(), &tags).unwrap();
            SHORT_RELOCATION.set(i == 1);
            assert!(execute(Lane::Rebalance, peer.as_fd(), read_sequence + 1).unwrap().replied);
            if i == 1 {
                assert_eq!(copy.poll().unwrap_err().kind(), io::ErrorKind::WriteZero);
                assert!(copy.terminal() && !host.lost());
                assert!(copy.continue_rebalance().is_err());
                let mut short = vec![0; exact.len()];
                writer.read_exact_at(&mut short, destinations[i]).unwrap();
                assert_eq!(&short[..RELOCATE_PAYLOAD_AT], &exact[..RELOCATE_PAYLOAD_AT]);
                assert!(short[RELOCATE_PAYLOAD_AT..].iter().all(|&b| b == 0));
                break;
            }
            assert!(matches!(copy.poll().unwrap(), Some(Completion::Done)));
            offer = copy.continue_rebalance().unwrap();
            assert!(host.reserve(Lane::Rebalance).unwrap().is_none());
            let mut copied = vec![0; exact.len()];
            writer.read_exact_at(&mut copied, destinations[i]).unwrap();
            assert_eq!(copied, exact);
        }
        assert!(host.reserve(Lane::Rebalance).unwrap().is_some());
    }

    #[test]
    fn relocation_seals_shape_short_and_exact_terminal() {
        assert_eq!(contract(1).unwrap()[9 + Lane::Rebalance as usize], 66);
        assert!(!Lane::Rebalance.allows(Op::Install) && !Lane::Write.allows(Op::Relocate));
        let (host, mut peers) = endpoints();
        let peer = peers[Lane::Rebalance as usize].take().unwrap();
        let member = tempfile::tempfile().unwrap();
        const AT: u64 = 512;
        member.set_len(4096).unwrap();
        let body = b"borrow the verified sealed payload";
        for (sequence, mode) in [(1, 0), (2, 1), (3, 2)] {
            let (mut tags, input, expected) = record(body);
            if mode == 0 { tags[0] ^= 1; }
            let mut work = host.reserve(Lane::Rebalance).unwrap().unwrap().relocate(
                &member, AT, input, RELOCATE_PAYLOAD_AT..RELOCATE_PAYLOAD_AT + body.len(), &tags).unwrap();
            assert!(host.reserve(Lane::Rebalance).unwrap().is_none());
            SHORT_RELOCATION.set(mode == 1);
            let terminal = execute(Lane::Rebalance, peer.as_fd(), sequence).unwrap();
            assert!(terminal.replied);
            let attempted = match mode { 0 => 0, 1 => RELOCATE_PAYLOAD_AT, _ => expected.len() };
            assert_eq!(terminal.work.bytes, attempted as u64);
            let status = work.poll();
            assert!(work.terminal() && !host.lost());
            let mut actual = vec![0; expected.len() + 2];
            member.read_exact_at(&mut actual, AT - 1).unwrap();
            assert_eq!((actual[0], actual[expected.len() + 1]), (0, 0));
            match mode {
                0 => { assert!(status.is_err()); assert!(actual.iter().all(|&b| b == 0)); }
                1 => {
                    assert_eq!(status.unwrap_err().kind(), io::ErrorKind::WriteZero);
                    assert_eq!(&actual[1..1 + RELOCATE_PAYLOAD_AT], &expected[..RELOCATE_PAYLOAD_AT]);
                    assert!(actual[1 + RELOCATE_PAYLOAD_AT..].iter().all(|&b| b == 0));
                }
                _ => {
                    assert!(matches!(status, Ok(Some(Completion::Done))));
                    assert_eq!(&actual[1..1 + expected.len()], &expected[..]);
                }
            }
        }
        let (tags, input, _) = record(body);
        let mut unknown = host.reserve(Lane::Rebalance).unwrap().unwrap().relocate(
            &member, AT, input, RELOCATE_PAYLOAD_AT..RELOCATE_PAYLOAD_AT + body.len(), &tags).unwrap();
        drop(peer);
        assert!(unknown.poll().is_err() && !unknown.terminal() && host.lost());
    }
}

#[cfg(test)]
mod wide_read_tests {
    use super::*;

    #[test]
    fn larger_assembly_and_wide_read_are_distinct_read_only_grants() {
        assert_eq!(contract(1).unwrap()[9 + Lane::Barrier as usize], 138);
        assert!(LANES.iter().all(|&lane| lane.allows(Op::Observe) == (lane == Lane::Barrier)));
        assert!(operation_length(Lane::Barrier, Op::Observe, [(0, MAX_IMAGE), (0, 0)]).is_ok());
        for ranges in [[(0, MAX_IMAGE + 1), (0, 0)], [(1, 1), (0, 0)], [(0, 1), (0, 1)]] {
            assert!(operation_length(Lane::Barrier, Op::Observe, ranges).is_err());
        }
        assert_eq!(contract(1).unwrap()[9 + Lane::Read as usize], 178);
        assert_eq!(contract(1).unwrap()[9 + Lane::Write as usize], 6);
        assert!(!Lane::WriteInput.allows(Op::Read));
        assert!(LANES.iter().all(|&lane| lane.allows(Op::WideRead) == (lane == Lane::Read)));
        let at = (2 * MAX_WIDE_READ_IMAGE) as u64;
        let wide = [(0, MAX_WIDE_READ_IMAGE - 1), (at, 1)];
        assert_eq!(operation_length(Lane::Read, Op::WideRead, wide).unwrap(), MAX_WIDE_READ_IMAGE);
        assert!(operation_length(Lane::Read, Op::Assemble, wide).is_err());
        let largest = [(0, 2 * MAX_IMAGE), (0, 0)];
        assert_eq!(operation_length(Lane::Read, Op::Assemble, largest).unwrap(), 2 * MAX_IMAGE);
        assert!(operation_length(Lane::Write, Op::Assemble, largest).is_err());
        assert!(operation_length(Lane::Read, Op::Assemble, [(0, 2 * MAX_IMAGE + 1), (0, 0)]).is_err());
        for op in [Op::Read, Op::Window, Op::Prepare, Op::Install] {
            assert!(operation_length(Lane::Read, op, wide).is_err());
            assert!(operation_length(Lane::Read, op, [(0, MAX_IMAGE + 1), (0, 0)]).is_err());
        }
        assert!(operation_length(Lane::Read, Op::WideRead, [(0, MAX_WIDE_READ_IMAGE), (at, 1)]).is_err());
        assert!(operation_length(Lane::Read, Op::WideRead, [(0, MAX_IMAGE + 1), (0, 0)]).is_err());
        assert!(operation_length(Lane::Read, Op::WideRead, [(0, MAX_IMAGE - 1), (at, 1)]).is_err());
        assert!(operation_length(Lane::Read, Op::WideRead, [(0, MAX_IMAGE), (at, MAX_WIDE_RECEIPT_FRAME + 1)]).is_err());
    }

    #[test]
    fn only_a_single_rebalance_source_borrows_the_relocation_bound() {
        let image = [(0, MAX_RELOCATION), (0, 0)];
        for lane in LANES {
            assert_eq!(operation_length(lane, Op::Read, image).is_ok(), lane == Lane::Rebalance);
        }
        for bad in [[(0, MAX_RELOCATION + 1), (0, 0)], [(0, MAX_IMAGE), (4096, 1)]] {
            assert!(operation_length(Lane::Rebalance, Op::Read, bad).is_err());
        }
    }

    #[test]
    fn one_sparse_reply_owns_its_whole_grant_until_consumer_release() {
        use std::convert::Infallible;
        let (host, mut peers) = endpoints();
        let peer = peers[Lane::Read as usize].take().unwrap();
        let len = 2 * MAX_IMAGE;
        let first = host.reserve_read_result().unwrap();
        let pressure = host.reserve_read_scratch((20 << 20) - MAX_IMAGE as u64 + 1).unwrap();
        let pieces = [(1, &b"A"[..]), (MAX_IMAGE + 2, &b"BC"[..])];
        assert!(host.project_pieces::<Infallible>(len, pieces).unwrap().is_none());
        assert_eq!(host.read_terminals(), (0, 0));
        drop(pressure);
        assert!(host.project_pieces::<Infallible>(len, [pieces[1], pieces[0]]).is_err());
        assert!(host.project_pieces::<Infallible>(len, [(len - 1, pieces[1].1)]).is_err());
        let mut job = host.project_pieces::<Infallible>(len, pieces).unwrap().unwrap();
        assert!(host.reserve_read_result().is_none());
        assert!(host.reserve(Lane::Read).unwrap().is_none());
        assert!(job.poll().unwrap().is_none());
        let done = execute(Lane::Read, peer.as_fd(), 1).unwrap();
        assert!(done.replied);
        assert_eq!(done.work.bytes, len as u64);
        let image = job.poll().unwrap().unwrap();
        assert!(host.reserve(Lane::Read).unwrap().is_some());
        assert!(host.reserve_read_result().is_none());
        assert!(host.reserve_read_scratch((20 << 20) - MAX_IMAGE as u64 + 1).is_none());
        let mut expected = vec![0; len];
        for (start, bytes) in pieces { expected[start..start + bytes.len()].copy_from_slice(bytes); }
        assert_eq!(image.bytes(), &expected);
        drop(image);
        let held = host.reserve_read_scratch(20 << 20).unwrap();
        let job = host.project_pieces::<Infallible>(4096, []).unwrap().unwrap();
        assert!(execute(Lane::Read, peer.as_fd(), 2).unwrap().replied);
        job.expire();
        assert_eq!(host.read_terminals(), (0, 2));
        assert!(!host.lost());
        let job = host.project_pieces::<Infallible>(4096, []).unwrap().unwrap();
        job.expire();
        assert!(host.lost());
        assert!(host.project_pieces::<Infallible>(4096, []).is_err());
        drop((held, first));
    }

    #[test]
    fn wide_pair_keeps_one_debit_through_same_port_mate_and_bounded_window() {
        let (host, mut peers) = endpoints();
        let peer = peers[Lane::Read as usize].take().unwrap();
        let returning = host.reserve_read_result().unwrap();
        let (other, _unused) = endpoints();
        let other_returning = other.reserve_read_result().unwrap();
        assert!(host.reserve_wide_read(&other_returning).is_none());
        let wide = host.reserve_wide_read(&returning).unwrap();
        assert!(host.reserve_wide_read(&returning).is_none());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let fd = File::create(&path).unwrap();
        let body = vec![0x69; MAX_WIDE_READ_IMAGE - 128];
        let receipt = [0x71; 128];
        let receipt_at = 2 * MAX_WIDE_READ_IMAGE as u64;
        fd.write_all_at(&body, 0).unwrap();
        fd.write_all_at(&receipt, receipt_at).unwrap();
        let member = File::open(path).unwrap();
        let ranges = [(0, body.len()), (receipt_at, receipt.len())];
        let mut read = host.reserve(Lane::Read).unwrap().unwrap()
            .read_framed(&member, ranges, Some(&wide), Some(ranges)).unwrap();
        let collect = |read: &mut Pending, seq, len| {
            let terminal = execute(Lane::Read, peer.as_fd(), seq).unwrap();
            assert!(terminal.replied);
            assert_eq!(terminal.work.bytes, len as u64);
            let Some(Completion::Read(image)) = read.poll().unwrap() else { panic!("expected a sealed read image"); };
            assert_eq!(image.len(), len);
            image
        };
        let primary = collect(&mut read, 1, MAX_WIDE_READ_IMAGE);
        assert_eq!(&primary[..body.len()], body.as_slice());
        assert_eq!(&primary[body.len()..], receipt.as_slice());
        let mut mate = read.read_framed_mate(&member, ranges, Some(&wide)).unwrap();
        let mate_image = collect(&mut mate, 2, MAX_WIDE_READ_IMAGE);
        assert_eq!(&*mate_image, &*primary);
        drop(mate_image);
        drop(mate);
        assert!(host.reserve_wide_read(&returning).is_none());
        assert!(host.reserve(Lane::Read).unwrap().unwrap().window(&primary, 1, MAX_IMAGE + 1).is_err());
        struct Slice(Image, WideReadSpace);
        impl ReadBacking for Slice {
            fn window(&self) -> io::Result<ReadWindow<'_>> {
                let _credit = &self.1;
                ReadWindow::entire(&self.0).restrict(MAX_IMAGE..MAX_IMAGE + 32)
            }
        }
        let mut window = host.project(Slice(primary, wide)).unwrap().unwrap();
        assert!(host.reserve_read_result().is_none(), "must prepay the result before lending the source");
        assert!(host.reserve_wide_read(&returning).is_none(), "the window still owns the original backing");
        assert!(execute(Lane::Read, peer.as_fd(), 3).unwrap().replied);
        let projected = window.poll().unwrap().unwrap();
        assert_eq!(projected.bytes(), &[0x69; 32]);
        assert!(host.reserve(Lane::Read).unwrap().is_some(), "delivery occupied the port");
        assert!(host.reserve_read_result().is_none());
        assert!(window.poll().is_err());
        drop(projected);
        assert!(host.reserve_read_result().is_some());
        assert!(host.reserve_wide_read(&returning).is_some());
        assert_eq!(host.read_terminals(), (2, 1));
    }
}
