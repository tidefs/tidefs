// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Optional local administration of one canonical block writer. The socket
//! never carries member paths, placements, I/O payloads, or write grants.
use rustix::{
    event::{poll, PollFd, PollFlags},
    net::sockopt::socket_peercred,
    process::geteuid,
};
use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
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
    /// Maximum 4 KiB data frames in a new bank pack; only one placement is published per job.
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
    _parent: fs::File,
    path: PathBuf,
}
impl SocketName {
    fn open(socket: &Path) -> io::Result<Self> {
        use std::{os::fd::AsRawFd, os::unix::fs::OpenOptionsExt};
        let parent = socket
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or(bad("specify a private socket directory"))?;
        let name = socket.file_name().ok_or(bad("invalid socket name"))?;
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32,
            )
            .open(parent)?;
        let m = dir.metadata()?;
        if m.uid() != geteuid().as_raw() || m.mode() & 0o077 != 0 {
            return Err(bad(
                "reclaim socket directory must be private and owned by the caller",
            ));
        }
        Ok(Self {
            path: PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name),
            _parent: dir,
        })
    }
}
fn peer(s: &UnixStream) -> io::Result<()> {
    if socket_peercred(s)?.uid != geteuid() {
        return Err(bad("untrusted reclaim control peer"));
    }
    Ok(())
}
// Absolute deadline, including an explicit EOF: extra bytes or a partial
// request do not apply an action. No owner lock is held for socket I/O.
fn record<const N: usize>(s: &UnixStream) -> io::Result<[u8; N]> {
    let (b, n) = bounded::<N>(s)?;
    if n != N {
        return Err(bad("short control record"));
    }
    Ok(b)
}
fn bounded<const N: usize>(mut s: &UnixStream) -> io::Result<([u8; N], usize)> {
    let end = Instant::now() + TIMEOUT;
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
            Ok(0) => return Ok((buf, used)),
            Ok(_) if used == N => return Err(bad("long reclaim control record")),
            Ok(n) => used += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}
struct FreshName {
    name: SocketName,
    identity: (u64, u64),
}
impl Drop for FreshName {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.name.path)
            .is_ok_and(|m| m.file_type().is_socket() && (m.dev(), m.ino()) == self.identity)
        {
            let _ = fs::remove_file(&self.name.path);
        }
    }
}
pub(super) struct Endpoint {
    listener: UnixListener,
    name: FreshName,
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
        let listener = UnixListener::bind(&socket.path)?;
        let m = fs::symlink_metadata(&socket.path)?;
        let name = FreshName {
            name: socket,
            identity: (m.dev(), m.ino()),
        };
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            name,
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
                let _name = self.name;
                loop {
                    let mut fds = [
                        PollFd::new(&rx, PollFlags::IN),
                        PollFd::new(&self.listener, PollFlags::IN),
                    ];
                    match poll(&mut fds, None) {
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(_) => break,
                        Ok(_) => (),
                    }
                    if !fds[0].revents().is_empty() {
                        break;
                    }
                    if let Ok((mut s, _)) = self.listener.accept() {
                        // Close early connections without queuing a command
                        // for the eventual writer or issuing its instance ID.
                        if let Some(control) = control.get() {
                            let _ = serve_one(&mut s, &self.token, &ids, control);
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
const STATES: [&str; 7] = [
    "disabled", "idle", "pending", "running", "complete", "blocked", "failed",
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
    let (request, n) = bounded::<{ capture::REQUEST_SIZE }>(s)?;
    if n == capture::REQUEST_SIZE && &request[..8] == capture::MAGIC {
        return capture::serve(s, &request, token, control);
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
                match control.apply_with_frames(a, if q[8] >= 6 { q[9] } else { 1 }) {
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
    if args.pack_frames.is_some() {
        if !matches!(code, 4 | 5) {
            return Err(bad("--pack-frames requires compact-one or recycle-one"));
        }
        code += 2;
    }
    if (code != 0) != args.instance.is_some() {
        return Err(bad(
            "status takes no instance; changes require --instance from live status",
        ));
    }
    let socket = SocketName::open(&args.socket)?;
    let mut s = UnixStream::connect(&socket.path)?;
    peer(&s)?;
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
    let b = record::<REPLY>(&s)?;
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
    let state = STATES.get(b[9] as usize).ok_or(bad("unknown job state"))?;
    let paused = b[10] != 0;
    let pid = u32::from_le_bytes(b[12..16].try_into().unwrap());
    let instance = hex(&b[16..32]);
    let pool = hex(&b[32..48]);
    let member = hex(&b[48..64]);
    let volume = hex(&b[64..80]);
    let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let (dispatches, slots, available, generation) = (word(80), word(88), word(96), word(104));
    if args.json {
        println!(
            "{}",
            serde_json::json!({"source":"live-canonical-ublk","pool_id":pool,"member_id":member,"volume_id":volume,"owner_pid":pid,"instance":instance,"state":state,"paused":paused,"dispatches":dispatches,"slots_examined":slots,"available_frames":available,"generation":generation})
        );
    } else {
        println!("Live reclaim on {pool}/{volume} (member {member})\nOwner PID: {pid}\nAttachment instance: {instance}\nJob: {state}, paused: {paused}\nDispatches: {dispatches}, slots examined: {slots}\nAvailable reuse slots: {available} at generation {generation}");
    }
    Ok(())
}

#[path = "block_live_snapshot.rs"]
pub(super) mod capture;
