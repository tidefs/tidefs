// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Optional local administration of one canonical block writer. The socket
//! never carries member paths, placements, I/O payloads, or write grants.
use rustix::{
    event::{poll, PollFd, PollFlags},
    fs::{flock, FlockOperation, OFlags},
    net::sockopt::socket_peercred,
    process::geteuid,
};
use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::{SocketAddr, UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};
use tidefs_local_member::{
    Error, NodeJobAction as Action, NodeJobControl, NodeReclaimState as State, NodeReclaimStatus,
};

const MAGIC: &[u8; 8] = b"TFSRCL01";
const REQUEST: usize = 32;
const REPLY: usize = 112;
const TIMEOUT: Duration = Duration::from_secs(1);
#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub(super) enum Op {
    Status,
    Pause,
    Resume,
    Cancel,
    /// Publish one member frame into a local pack without retiring any pack.
    CompactOne,
    /// Allow one session-owned pack replacement in a private, unshared store.
    RecycleOne,
    /// Merge two session-owned bank packs into one unused slot; requires --pack-frames.
    Coalesce,
    /// Retire one unreferenced session-owned bank pack without moving any data.
    RetireOne,
}
impl Op {
    fn code(self) -> u8 {
        match self {
            Self::Status => 0,
            Self::Pause => 1,
            Self::Resume => 2,
            Self::Cancel => 3,
            Self::CompactOne => 4,
            Self::RecycleOne => 5,
            Self::Coalesce => 8,
            Self::RetireOne => 9,
        }
    }
}
#[derive(clap::Args, Debug)]
pub struct Args {
    #[arg(value_enum)]
    action: Op,
    /// Job socket specified when starting this canonical block writer.
    #[arg(long)]
    socket: PathBuf,
    /// Attachment ID returned by status. Required for every change.
    #[arg(long,value_parser=super::super::pool::canonical_id)]
    instance: Option<[u8; 16]>,
    /// Maximum 4 KiB data frames in a new bank pack. Only coalesce moves all selected frames.
    #[arg(long,value_parser=clap::value_parser!(u8).range(2..=17))]
    pack_frames: Option<u8>,
    /// Export the live job observation as JSON.
    #[arg(long)]
    json: bool,
}
fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
// Open the directory first and check the descriptor we actually use. Bind,
// connect and cleanup cannot be redirected by a renamed ancestor. Linux only.
struct SocketName {
    parent: fs::File,
    path: PathBuf,
}
impl SocketName {
    fn open(socket: &Path) -> io::Result<Self> {
        let parent = socket
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or(bad("specify a private socket directory"))?;
        let name = socket.file_name().ok_or(bad("invalid socket name"))?;
        let dir = private_directory(parent)?;
        let path = directory_entry(&dir).join(name);
        SocketAddr::from_pathname(&path)?;
        Ok(Self { path, parent: dir })
    }

    fn connect(&self) -> io::Result<UnixStream> {
        // A blocking AF_UNIX connect can wait indefinitely before any of the
        // exchange deadlines apply. Do not send or retry when admission fails.
        let stream = super::super::live_owner::try_connect_owner_socket(&self.path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(error.kind(), "block job socket queue is full; no request sent")
                } else {
                    error
                }
            })?;
        peer(&stream)?;
        Ok(stream)
    }
}
fn directory_entry(dir: &fs::File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}
fn private_directory(path: &Path) -> io::Result<fs::File> {
    let fd = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW).bits() as i32)
        .open(path)?;
    let m = fd.metadata()?;
    if m.uid() != geteuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(bad("reclaim socket directory must be private and owned by the caller"));
    }
    Ok(fd)
}

fn peer(s: &UnixStream) -> io::Result<()> {
    if socket_peercred(s)?.uid != geteuid() {
        return Err(bad("untrusted reclaim control peer"));
    }
    Ok(())
}
// Absolute deadline, including an explicit EOF: extra bytes or a partial
// request do not apply an action. No owner lock is held for socket I/O.
fn record<const N: usize>(s: &UnixStream, timeout: Duration) -> io::Result<[u8; N]> {
    let (b, n) = bounded::<N>(s, timeout)?;
    if n != N {
        return Err(bad("short control record"));
    }
    Ok(b)
}
fn bounded<const N: usize>(mut s: &UnixStream, timeout: Duration) -> io::Result<([u8; N], usize)> {
    let end = Instant::now() + timeout;
    let mut buf = [0; N];
    let mut used = 0;
    loop {
        let left = end
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(bad("reclaim control deadline"))?;
        s.set_read_timeout(Some(left))?;
        let mut tail = [0];
        let out = if used == N {
            &mut tail[..]
        } else {
            &mut buf[used..]
        };
        match s.read(out) {
            Ok(0) if Instant::now() < end => return Ok((buf, used)),
            Ok(0) => return Err(bad("reclaim control deadline")),
            Ok(_) if used == N => return Err(bad("long reclaim control record")),
            Ok(n) => used += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}
struct FreshName {
    name: SocketName,
    witness: PathBuf,
    identity: (u64, u64),
    _guard: fs::File,
}
impl FreshName {
    fn bind(name: SocketName) -> io::Result<(UnixListener, Self)> {
        let base = name.path.file_name().ok_or(bad("invalid socket name"))?;
        let key = blake3::hash(base.as_encoded_bytes()).to_hex();
        let path = directory_entry(&name.parent).join(format!(".tidefs-job-{key}"));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        // Keep this directory inode across launches. Never use a PID or a
        // failed connect as evidence that the endpoint belongs to us.
        let guard = private_directory(&path)?;
        flock(&guard, FlockOperation::NonBlockingLockExclusive)?;
        let witness = directory_entry(&guard).join("socket");
        let prior = socket_identity(&witness)?;
        match socket_identity(&name.path)? {
            None => (),
            Some(identity) if Some(identity) == prior => fs::remove_file(&name.path)?,
            Some(_) => return Err(rustix::io::Errno::ADDRINUSE.into()),
        }
        if prior.is_some() {
            fs::remove_file(&witness)?;
        }
        // Linux connects through either name for this inode. Keeping the
        // bound name as a witness means there is no unattested public socket,
        // even if the launcher dies during publication or cleanup.
        let listener = UnixListener::bind(&witness)?;
        let identity = socket_identity(&witness)?.ok_or(bad("lost reclaim socket"))?;
        let bound = Self {
            name,
            witness,
            identity,
            _guard: guard,
        };
        fs::hard_link(&bound.witness, &bound.name.path)?;
        Ok((listener, bound))
    }
}
fn socket_identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() && m.uid() == geteuid().as_raw() => {
            Ok(Some((m.dev(), m.ino())))
        }
        Ok(_) => Err(rustix::io::Errno::ADDRINUSE.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
impl Drop for FreshName {
    fn drop(&mut self) {
        match socket_identity(&self.name.path) {
            Ok(Some(identity)) if identity == self.identity => {
                if fs::remove_file(&self.name.path).is_err() {
                    return; // Keep the witness if the public name may remain.
                }
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => (),
            Err(_) => return,
        }
        if socket_identity(&self.witness).ok().flatten() == Some(self.identity) {
            let _ = fs::remove_file(&self.witness);
        }
    }
}
pub(super) struct Endpoint {
    listener: UnixListener,
    _name: FreshName,
    token: [u8; 16],
}
impl Endpoint {
    pub(super) fn bind(path: &Path) -> io::Result<Self> {
        let socket = SocketName::open(path)?;
        let mut token = [0; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
        if token == [0; 16] {
            return Err(bad("invalid attachment identity"));
        }
        let (listener, name) = FreshName::bind(socket)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            _name: name,
            token,
        })
    }
    // Allocate the endpoint, wake pair and thread before taking over a member;
    // no request is applied until this exact backend is ready.
    pub(super) fn reserve(self, ids: [[u8; 16]; 3]) -> io::Result<Server> {
        let (quit, rx) = UnixStream::pair()?;
        let binding = Arc::new(OnceLock::new());
        let control = Arc::clone(&binding);
        let handle = thread::Builder::new()
            .name("tidefs-job-admin".into())
            .spawn(move || {
                // Keep the complete endpoint so the listener drops before
                // the name and its exclusion guard.
                let endpoint = self;
                loop {
                    let mut fds = [
                        PollFd::new(&rx, PollFlags::IN),
                        PollFd::new(&endpoint.listener, PollFlags::IN),
                    ];
                    match poll(&mut fds, None) {
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(_) => break,
                        Ok(_) => (),
                    }
                    if !fds[0].revents().is_empty() {
                        break;
                    }
                    if let Ok((mut s, _)) = endpoint.listener.accept() {
                        // Close early connections without queuing a command
                        // for the eventual writer or issuing its instance ID.
                        if let Some(control) = control.get() {
                            let _ = serve_one(&mut s, &endpoint.token, &ids, control);
                        }
                    }
                }
            })?;
        Ok(Server {
            quit,
            binding,
            handle: Some(handle),
        })
    }
}
pub(super) struct Server {
    binding: Arc<OnceLock<NodeJobControl>>,
    quit: UnixStream,
    handle: Option<thread::JoinHandle<()>>,
}
impl Server {
    pub(super) fn activate(&self, control: NodeJobControl) {
        assert!(self.binding.set(control).is_ok(), "job control already active");
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.quit.shutdown(Shutdown::Both);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
const STATES: [&str; 8] = [
    "disabled", "idle", "pending", "running", "complete", "blocked", "failed", "fenced",
];

fn payload(b: &mut [u8; REPLY], s: NodeReclaimStatus) {
    b[9] = match s.state {
        State::Disabled => 0,
        State::Idle => 1,
        State::Pending => 2,
        State::Running => 3,
        State::Complete => 4,
        State::Blocked => 5,
        State::Failed => 6,
        State::Fenced => 7,
    };
    b[10] = u8::from(s.paused);
    for (out, n) in
        b[80..]
            .chunks_exact_mut(8)
            .zip([s.dispatches, s.slots_examined, s.available, s.generation])
    {
        out.copy_from_slice(&n.to_le_bytes());
    }
}
fn serve_one(
    s: &mut UnixStream,
    token: &[u8; 16],
    ids: &[[u8; 16]; 3],
    control: &NodeJobControl,
) -> io::Result<()> {
    peer(s)?;
    let (request, n) = bounded::<{ capture::REQUEST_SIZE }>(s, TIMEOUT)?;
    if n == capture::REQUEST_SIZE {
        if &request[..8] == capture::MAGIC {
            return capture::serve(s, &request, token, control);
        }
        if &request[..8] == capture::STATUS_MAGIC {
            return capture::serve_status(s, &request, token, control);
        }
    }
    if n != REQUEST {
        return Err(bad("unknown control record"));
    }
    let q = &request[..REQUEST];
    let mut b = [0; REPLY];
    b[..8].copy_from_slice(MAGIC);
    b[12..16].copy_from_slice(&std::process::id().to_le_bytes());
    b[16..32].copy_from_slice(token);
    for (dst, id) in b[32..80].chunks_exact_mut(16).zip(ids) {
        dst.copy_from_slice(id)
    }
    let op = match q[8] {
        0 => Some(Action::Status),
        1 => Some(Action::Pause),
        2 => Some(Action::Resume),
        3 => Some(Action::Cancel),
        4 => Some(Action::CompactOne),
        5 => Some(Action::RecycleOne),
        6 if (2..=17).contains(&q[9]) => Some(Action::CompactOne),
        7 if (2..=17).contains(&q[9]) => Some(Action::RecycleOne),
        8 if (2..=17).contains(&q[9]) => Some(Action::Coalesce),
        9 if q[9] == 0 => Some(Action::RetireOne),
        _ => None,
    };
    match op {
        Some(a)
            if &q[..8] == MAGIC
                && (q[8] >= 6 || q[9] == 0)
                && q[10..16] == [0; 6]
                && (a != Action::Status || q[16..] == [0; 16]) =>
        {
            if include!("job_instance.in") {
                b[8] = 1
            } else {
                match control.apply_with_frames(a, if (6..=8).contains(&q[8]) { q[9] } else { 1 }) {
                    Ok(st) => payload(&mut b, st),
                    Err(Error::MemberBusy) => b[8] = 4,
                    Err(_) => b[8] = 3,
                }
            }
        }
        _ => b[8] = 2,
    }
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(&b)?;
    s.shutdown(Shutdown::Write)
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
pub(super) fn client(args: Args) -> io::Result<()> {
    let mut code = args.action.code();
    match (code, args.pack_frames) {
        (4 | 5, Some(_)) => code += 2,
        (8, None) => return Err(bad("coalesce requires --pack-frames")),
        (8, Some(_)) | (_, None) => (),
        (_, Some(_)) => return Err(bad("--pack-frames requires compact-one, recycle-one or coalesce")),
    }
    if (code != 0) != args.instance.is_some() {
        return Err(bad(
            "status takes no instance; changes require --instance from live status",
        ));
    }
    let socket = SocketName::open(&args.socket)?;
    let mut s = socket.connect()?;
    let mut q = [0; REQUEST];
    q[..8].copy_from_slice(MAGIC);
    q[8] = code;
    q[9] = args.pack_frames.unwrap_or(0);
    if let Some(instance) = args.instance {
        q[16..].copy_from_slice(&instance)
    }
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(&q)?;
    s.shutdown(Shutdown::Write)?;
    let b = record::<REPLY>(&s, TIMEOUT)?;
    if &b[..8] != MAGIC {
        return Err(bad("unknown reclaim reply version"));
    }
    match b[8] {
        0 => (),
        1 => return Err(bad("stale attachment instance; inspect live status")),
        2 => return Err(bad("invalid reclaim request")),
        4 => return Err(bad("live writer busy; retry this command")),
        _ => return Err(bad("reclaim command refused by owner")),
    }
    if args.instance.is_some_and(|v| b[16..32] != v)
        || b[10] > 1
        || b[11] != 0
        || b[16..32] == [0; 16]
    {
        return Err(bad("invalid reclaim receipt"));
    }
    let state = *STATES.get(b[9] as usize).ok_or(bad("unknown job state"))?;
    let paused = b[10] != 0;
    let pid = u32::from_le_bytes(b[12..16].try_into().unwrap());
    let instance = hex(&b[16..32]);
    let pool = hex(&b[32..48]);
    let member = hex(&b[48..64]);
    let volume = hex(&b[64..80]);
    let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let (dispatches, slots, available, generation) = (word(80), word(88), word(96), word(104));
    let delivery = (|| {
        let mut stdout = io::stdout().lock();
        if args.json {
            writeln!(
                stdout,
                "{}",
                serde_json::json!({"source":"live-canonical-ublk","pool_id":pool,"member_id":member,"volume_id":volume,"owner_pid":pid,"instance":instance,"state":state,"paused":paused,"dispatches":dispatches,"slots_examined":slots,"available_frames":available,"generation":generation})
            )?;
        } else {
            writeln!(stdout, "Live reclaim on {pool}/{volume} (member {member})\nOwner PID: {pid}\nAttachment instance: {instance}\nJob: {state}, paused: {paused}\nDispatches: {dispatches}, slots examined: {slots}\nAvailable reuse slots: {available} at generation {generation}")?;
            if state == "fenced" {
                writeln!(stdout, "Generation is the last confirmed head, not a recovery result.")?;
            }
        }
        stdout.flush()
    })();
    delivery.map_err(|error| {
        let message = if matches!(args.action, Op::Status) {
            format!("failed to write live reclaim status to stdout: {error}")
        } else {
            let action = clap::ValueEnum::to_possible_value(&args.action);
            let action = action.as_ref().map_or("change", |value| value.get_name());
            format!("failed to write live reclaim receipt to stdout: {error}; owner confirmed {action} on {pool}/{volume} (member {member}, instance {instance}): job {state}, paused: {paused}, generation {generation}; inspect `block reclaim status` on the same socket before retrying")
        };
        io::Error::new(error.kind(), message)
    })
}

#[path = "block_live_snapshot.rs"]
pub(super) mod capture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_record_needs_eof_within_the_read_budget() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"done").unwrap();
        let error = record::<4>(&reader, Duration::from_millis(100)).unwrap_err();
        assert!(matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
            || error.to_string() == "reclaim control deadline", "{error}");

        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"done").unwrap();
        writer.shutdown(Shutdown::Write).unwrap();
        assert_eq!(record::<4>(&reader, TIMEOUT).unwrap(), *b"done");
    }
}
