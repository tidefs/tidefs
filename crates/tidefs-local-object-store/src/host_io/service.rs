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

fn connect() -> io::Result<UnixStream> {
    private_directory()?;
    let deadline = Instant::now() + STARTUP;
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
const OPERATIONS: [Op; 8] = [Op::Prepare, Op::Read, Op::Install, Op::Sync, Op::Window, Op::Assemble, Op::Relocate, Op::WideRead];
const REGISTRATION: usize = 9 + LANES.len();
// Older providers understood the handoff plan but refused block media
// after selecting both roots. Reject either mismatch before lending rights.
const REQUIRED_FEATURES: u8 = 0x80 | 0x40; // operation masks, block handoff
const MAX_ENDPOINTS: usize = 3 * MAX_PORTS + (LANES.len() - 3);

fn contract(count: usize) -> io::Result<[u8; REGISTRATION]> {
    if !(1..=MAX_PORTS).contains(&count) { return Err(invalid("unknown host I/O width")); }
    let mut bytes = [0; REGISTRATION];
    bytes[..4].copy_from_slice(&MAGIC);
    bytes[4..9].copy_from_slice(&[REQUIRED_FEATURES | count as u8, REQUEST as u8, REPLY as u8,
        (MAX_IMAGE >> 16) as u8, (barrier::LIMIT >> 10) as u8]);
    for lane in LANES {
        for op in OPERATIONS {
            if lane.allows(op) { bytes[9 + lane as usize] |= 1 << (op as u8 - 1); }
        }
    }
    Ok(bytes)
}

type Registration = (i32, [Vec<Port>; LANES.len()]);

pub(super) fn register(count: usize) -> io::Result<Registration> {
    // An idle host may close its listener between connect and the first
    // response. Registration transfers no Pool claim or work. Drop every
    // partial endpoint before making one new cold attempt.
    match register_with(connect()?, count) {
        Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof) => register_with(connect()?, count),
        result => result,
    }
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

fn register_with(mut stream: UnixStream, count: usize) -> io::Result<Registration> {
    let provider = rustix::net::sockopt::socket_peercred(&stream)?;
    let pid = provider.pid.as_raw_pid();
    let request = contract(count)?;
    let deadline = Instant::now() + STARTUP;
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
    for (lane, row) in LANES.into_iter().zip(&mut ports) {
        for _ in 0..width(lane, count) {
            stream.set_read_timeout(Some(remaining(deadline)?))?;
            let mut reply = [0];
            let [Some(socket), None, None, None] = receive(stream.as_fd(), &mut reply, RecvFlags::empty())? else {
                return Err(invalid("invalid host slot descriptor"));
            };
            if reply != [lane as u8] { return Err(invalid("invalid host lane")); }
            identities[received] = accept_endpoint(&socket, pid, provider.uid.as_raw(), &identities[..received])?;
            received += 1;
            row.push(Port { socket, busy: AtomicBool::new(false), next: AtomicU64::new(1), other: AtomicU64::new(0), members: AtomicU64::new(0) });
        }
    }
    Ok((pid, ports))
}

struct Endpoint {
    socket: Arc<OwnedFd>,
    next: u64,
    // One account for the import, not one weight per connected port. All
    // changes to the account are under this lane's scheduling lock.
    account: Arc<ServiceAccount>,
}

const COST_UNIT: u64 = 16 * 1024;
// Running work is provisionally priced at its lane's maximum. Settlement
// uses the actual transferred bytes, and never changes other lane credits.
const RUNNING_PRICE: u64 = framed_cost((MAX_IMAGE + barrier::LIMIT) as u64);
const RUNNING_READ_PRICE: u64 = framed_cost(MAX_WIDE_READ_IMAGE as u64);

const fn framed_cost(bytes: u64) -> u64 { 1 + bytes.div_ceil(COST_UNIT) }

#[derive(Default)]
struct ServiceAccount {
    settled: AtomicU64,
    running: AtomicU64,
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
        while scan != 0 {
            let i = (self.cursor + scan.trailing_zeros() as usize) % MAX_LANE_SLOTS;
            let port = self.ports[i].as_ref().expect("armed host port");
            let base = self.floor.max(port.account.settled.load(Ordering::Relaxed));
            let running = port.account.running.load(Ordering::Relaxed);
            let running_price = if lane == Lane::Read { RUNNING_READ_PRICE } else { RUNNING_PRICE };
            let price = base.saturating_add(running * running_price);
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
        (index, Arc::clone(&port.socket), port.next)
    }

    fn settle(&self, index: usize, bytes: u64) {
        let account = &self.ports[index].as_ref().expect("dispatched host port").account;
        let left = account.running.fetch_sub(1, Ordering::Relaxed);
        debug_assert!(left > 0);
        let settled = account.settled.load(Ordering::Relaxed);
        account.settled.store(settled.saturating_add(framed_cost(bytes)), Ordering::Relaxed);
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
    fn start(lane: Lane, workers: usize, budget: WorkerBudget) -> io::Result<Arc<Self>> {
        let queue = Arc::new(Self {
            lane, budget, ready: ReadySet::new()?,
            roster: Mutex::new(Roster {
                ports: Vec::with_capacity(MAX_LANE_SLOTS),
                ready: 0, polling: false, base_busy: false, retrying: false, cursor: 0, floor: 0,
            }),
            runnable: Condvar::new(),
            in_use: AtomicU64::new(0),
        });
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

    fn add(&self, stream: &UnixStream, account: Arc<ServiceAccount>) -> io::Result<()> {
        let (client, socket) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
        {
            let mut roster = self.roster.lock().unwrap();
            let ports = &mut roster.ports;
            let index = ports.iter().position(Option::is_none).unwrap_or(ports.len());
            if index >= MAX_LANE_SLOTS { return Err(io::ErrorKind::WouldBlock.into()); }
            self.ready.arm(socket.as_fd(), index as u64, true)?;
            let port = Some(Endpoint { socket: Arc::new(socket), next: 1, account });
            if index == ports.len() { ports.push(port); } else { ports[index] = port; }
            self.in_use.fetch_add(1, Ordering::Release);
        }
        send(stream.as_fd(), &[self.lane as u8], &[client.as_fd()], SendFlags::empty())
    }

    fn take(&self) -> (usize, Arc<OwnedFd>, u64, Option<WorkerPermit>) {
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
        (index, socket, sequence, debit)
    }

    fn run(&self) {
        loop {
            let (index, socket, sequence, debit) = self.take();
            let result = execute(self.lane, socket.as_fd(), sequence);
            let base = debit.is_none();
            // execute has consumed the loan and attempted the terminal
            // send even if its owner disconnected during member I/O.
            drop(debit);
            let mut roster = self.roster.lock().unwrap();
            if base { roster.base_busy = false; }
            if roster.ready != 0 { self.runnable.notify_one(); }
            // Replace the provisional price exactly once after the loan is
            // gone. A lost terminal send cannot erase work already tried.
            roster.settle(index, result.as_ref().map_or(0, |terminal| terminal.bytes));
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

fn admit(mut stream: UnixStream, lanes: &[Arc<Queue>]) -> io::Result<()> {
    authenticate(&stream)?;
    let mut request = [0; REGISTRATION];
    let deadline = Instant::now() + STARTUP;
    let mut filled = 0;
    while filled != request.len() {
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        match stream.read(&mut request[filled..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    let count = usize::from(request[4] & !REQUIRED_FEATURES);
    if request != contract(count)? {
        return Err(invalid("unknown host I/O registration"));
    }
    // This loop is the only publisher; workers only remove occupied rows.
    // Saturation is known before sending any of the cross-lane registration.
    if lanes.iter().any(|q| q.in_use.load(Ordering::Acquire) as usize + width(q.lane, count) > MAX_LANE_SLOTS) {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    for queue in lanes {
        let account = Arc::new(ServiceAccount::default());
        for _ in 0..width(queue.lane, count) {
            stream.set_write_timeout(Some(remaining(deadline)?))?;
            queue.add(&stream, Arc::clone(&account))?;
        }
    }
    Ok(())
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
    let listener = UnixListener::bind(LISTENER)?;
    listener.set_nonblocking(true)?;
    let mut fds = [PollFd::new(&listener, PollFlags::IN)];
    let idle = Timespec { tv_sec: 15, tv_nsec: 0 };
    loop {
        match poll(&mut fds, Some(&idle)) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(0) if lanes.iter().all(|q| q.in_use.load(Ordering::Acquire) == 0) => break,
            Ok(0) => continue,
            Ok(_) => {}
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // A failed registration closes its client ports. The same
                // HUP path retires a partial set and a dead Pool's slots.
                let _ = admit(stream, &lanes);
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => {}
            Err(error) => return Err(error),
        }
    }
    fs::remove_file(LISTENER)
}

struct Terminal {
    bytes: u64,
    replied: bool,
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
    let metadata = match (op, length - REQUEST) {
        (Op::Relocate, RELOCATE_METADATA) => Some(extra.try_into().expect("fixed relocation metadata")),
        (Op::Relocate, _) | (_, 1..) => return Err(invalid("wrong operation packet length")),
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
    // Price validated framed demand, not untrusted claimed lengths or
    // elapsed time. Relocate's second row describes bytes already priced.
    let (bytes, result) = match operation_length(op, ranges) {
        Ok(length) => {
            let bytes = length + if op == Op::Sync { ranges[1].1 } else { 0 };
            (bytes as u64, perform(op, ranges, rights, metadata, &mut reply))
        }
        Err(error) => { drop(rights); (0, Err(error)) }
    };
    // Consume every lent descriptor inside perform. Even a failed write
    // is terminal only after the provider can no longer touch those bytes.
    if let Err(error) = result {
        let errno = error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error());
        reply[8..12].copy_from_slice(&errno.to_le_bytes());
        reply[13] = 0;
        reply[16..].fill(0);
    }
    let replied = send(socket, &reply, &[], SendFlags::DONTWAIT).is_ok();
    Ok(Terminal { bytes, replied })
}

fn perform(op: Op, ranges: [(u64, usize); 2], rights: [Option<OwnedFd>; 4],
    metadata: Option<&[u8; RELOCATE_METADATA]>, reply: &mut [u8; REPLY]) -> io::Result<()>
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
        return read_member(&member, output.into(), ranges);
    }
    let flags = fcntl_getfl(&member)?;
    let member_ranges = match op {
        Op::Sync => &ranges[1..],
        Op::Relocate => &ranges[..1], // second row addresses the sealed input, not the member
        _ => &ranges[..],
    };
    if !(meta.is_file() || meta.file_type().is_block_device())
        || flags.intersects(OFlags::APPEND | OFlags::PATH | OFlags::DIRECT)
        || matches!(op, Op::Read | Op::WideRead) && flags.intersects(OFlags::WRONLY | OFlags::RDWR)
        || !matches!(op, Op::Read | Op::WideRead) && !flags.intersects(OFlags::WRONLY | OFlags::RDWR)
        // The first Sync row prices the separately sealed plan, not an
        // address on the member. Barrier validates its own operations.
        || meta.is_file() && member_ranges.iter().any(|&(offset, n)| offset + n as u64 > meta.len())
    {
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
            let result = barrier::execute(&member, limit, &plan, prior.as_deref().map(|bytes| (ranges[1].0, bytes)), &mut refused);
            reply[14] = u8::from(refused && meta.is_file() && result.as_ref().is_err_and(|e| {
                e.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error())
            }));
            result
        }
        (Op::Install, Some(input)) => {
            let image = Image::open(input.into(), len)?;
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
            let written = rustix::io::pwritev(&member, &parts[..], offset)?;
            if written != len {
                reply[14] = 1; // only actual short completion receives a recoverable mark
                return Err(io::ErrorKind::WriteZero.into());
            }
            Ok(())
        }
        (Op::Read | Op::WideRead, Some(output)) => read_member(&member, output.into(), ranges),
        _ => Err(invalid("unsupported member operation")),
    }
}

fn read_member(member: &File, output: File, ranges: [(u64, usize); 2]) -> io::Result<()> {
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
            let count = splice(member, Some(&mut offset), &writer, None, left, SpliceFlags::empty())?;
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
    let error = register_with(client, 1).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "duplicate host endpoint");
    let mut request = [0; REGISTRATION];
    (&server).read_exact(&mut request).unwrap();
    assert_eq!(request, contract(1).unwrap());
}

#[cfg(test)]
mod routing_tests {
    use super::*;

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
        assert_eq!(terminal.bytes, bytes);
        roster.settle(index, terminal.bytes);
        roster.ports[index].as_mut().unwrap().next += 1;
        let mut reply = [0; REPLY];
        assert!(matches!(receive(client.as_fd(), &mut reply, RecvFlags::DONTWAIT).unwrap(), [None, None, None, None]));
        assert_eq!(&reply[..8], &sequence.to_le_bytes());
        assert_eq!(reply[12], Op::Read as u8);
        i32::from_le_bytes(reply[8..12].try_into().unwrap())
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

    fn endpoint() -> (HostIo, OwnedFd) {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (socket, peer) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None).unwrap();
        let mut ports = std::array::from_fn(|_| Vec::new());
        ports[Lane::Rebalance as usize].push(Port { socket, busy: AtomicBool::new(false),
            next: AtomicU64::new(1), other: AtomicU64::new(0), members: AtomicU64::new(0) });
        (HostIo::from_registration(Image::empty().unwrap(), 0, ports, WorkerBudget::new(Some(0))), peer)
    }

    pub(crate) fn fixture(short: bool) -> (HostIo, thread::JoinHandle<(u64, OwnedFd)>) {
        let (host, peer) = endpoint();
        let worker = thread::spawn(move || {
            let timeout = Timespec { tv_sec: 10, tv_nsec: 0 };
            let mut fds = [PollFd::new(&peer, PollFlags::IN)];
            assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1, "no captured relocation posted");
            SHORT_RELOCATION.set(short);
            let terminal = execute(Lane::Rebalance, peer.as_fd(), 1).unwrap();
            assert!(terminal.replied);
            (terminal.bytes, peer)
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
    fn relocation_seals_shape_short_and_exact_terminal() {
        assert_eq!(contract(1).unwrap()[9 + Lane::Rebalance as usize], 66);
        assert!(!Lane::Rebalance.allows(Op::Install) && !Lane::Write.allows(Op::Relocate));
        let (host, peer) = endpoint();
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
            assert_eq!(terminal.bytes, expected.len() as u64);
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

    fn endpoint() -> (HostIo, OwnedFd) {
        let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
        let (socket, peer) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None).unwrap();
        let mut ports = std::array::from_fn(|_| Vec::new());
        ports[Lane::Read as usize].push(Port { socket, busy: AtomicBool::new(false),
            next: AtomicU64::new(1), other: AtomicU64::new(0), members: AtomicU64::new(0) });
        (HostIo::from_registration(Image::empty().unwrap(), 0, ports, WorkerBudget::new(Some(0))), peer)
    }

    #[test]
    fn wide_read_does_not_change_other_wire_bounds_or_lanes() {
        assert_eq!(contract(1).unwrap()[9 + Lane::Read as usize], 178);
        assert_eq!(contract(1).unwrap()[9 + Lane::Write as usize], 6);
        assert!(!Lane::WriteInput.allows(Op::Read));
        assert!(LANES.iter().all(|&lane| lane.allows(Op::WideRead) == (lane == Lane::Read)));
        let at = (2 * MAX_WIDE_READ_IMAGE) as u64;
        let wide = [(0, MAX_WIDE_READ_IMAGE - 1), (at, 1)];
        assert_eq!(operation_length(Op::WideRead, wide).unwrap(), MAX_WIDE_READ_IMAGE);
        for op in [Op::Read, Op::Window, Op::Assemble, Op::Prepare, Op::Install] {
            assert!(operation_length(op, wide).is_err());
            assert!(operation_length(op, [(0, MAX_IMAGE + 1), (0, 0)]).is_err());
        }
        assert!(operation_length(Op::WideRead, [(0, MAX_WIDE_READ_IMAGE), (at, 1)]).is_err());
        assert!(operation_length(Op::WideRead, [(0, MAX_IMAGE + 1), (0, 0)]).is_err());
        assert!(operation_length(Op::WideRead, [(0, MAX_IMAGE - 1), (at, 1)]).is_err());
        assert!(operation_length(Op::WideRead, [(0, MAX_IMAGE), (at, MAX_WIDE_RECEIPT_FRAME + 1)]).is_err());
    }

    #[test]
    fn wide_pair_keeps_one_debit_through_same_port_mate_and_bounded_window() {
        let (host, peer) = endpoint();
        let returning = host.reserve_read_result().unwrap();
        let (other, _unused) = endpoint();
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
            .read_framed(&member, ranges, Some(&wide)).unwrap();
        let collect = |read: &mut Pending, seq, len| {
            let terminal = execute(Lane::Read, peer.as_fd(), seq).unwrap();
            assert!(terminal.replied);
            assert_eq!(terminal.bytes, len as u64);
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
        let mut window = host.reserve(Lane::Read).unwrap().unwrap()
            .window_with_wide(&primary, MAX_IMAGE, 32, Some(&wide)).unwrap();
        drop(primary);
        drop(wide);
        assert!(host.reserve_wide_read(&returning).is_none(), "the window still owns the original backing");
        let projected = collect(&mut window, 3, 32);
        assert_eq!(&*projected, &[0x69; 32]);
        drop(window);
        assert!(host.reserve_wide_read(&returning).is_some());
        assert_eq!(host.read_terminals(), (2, 1));
    }
}
