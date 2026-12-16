// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded checkpoint operations on one host WRITE service.

use super::raw_receipt_selection::PreparedSelectorIo;
use super::raw_receipt_wire::{Choice, LEN};
use super::BlockStoreIdentity;
use rustix::net::{
    accept_with, bind, connect, listen, recv, recvmsg, send, sendmsg, socket_with, AddressFamily,
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType,
};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use rustix::fs::{flock, FlockOperation, OFlags};
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HEADER: [u8; 4] = *b"TPS1";
const SIZE: usize = 36 + 2 * LEN;
const PREFIX: [u8; 4] = *b"TPP1";
const PREFIX_PAIR: [u8; 4] = *b"TPP2";
const PREFIX_SIZE: usize = SIZE + 24;
const WRITE_CREDITS: &str = "write-credits";
const RESERVED_LANE: &str = "write-prefix";
// A full pair is the fixed unit: owner prefix and readback, sealed
// transfer, worker scratch. This prices payload buffers, not process RSS.
const PREFIX_CREDIT_BYTES: usize = 4 * (crate::pool::MAX_MAPPING_PAIR_PREPARE_BYTES as usize + super::RECORD_HEADER_LEN);
const MAX_CREDITS: usize = 8;

fn open_credit(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true).write(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(invalid("host WRITE credit is not a private regular file"));
    }
    Ok(file)
}

fn create_credits(directory: &Path) -> io::Result<Option<PathBuf>> {
    let Some(value) = std::env::var_os("TIDEFS_EXPERIMENT_HOST_WRITE_ADMISSION") else { return Ok(None); };
    let value = value.to_str().ok_or_else(|| invalid("invalid host WRITE limits"))?;
    let (slots, bytes) = value.split_once(':').ok_or_else(|| invalid("host WRITE limits expect slots:bytes"))?;
    let slots: usize = slots.parse().map_err(|_| invalid("invalid host WRITE slot limit"))?;
    let bytes: usize = bytes.parse().map_err(|_| invalid("invalid host WRITE byte limit"))?;
    if !(1..=MAX_CREDITS).contains(&slots) { return Err(invalid("host WRITE slot limit out of range")); }
    let count = slots.min(bytes / PREFIX_CREDIT_BYTES);
    if count == 0 { return Err(invalid("host WRITE limits do not fund one slot")); }
    let root = directory.join(WRITE_CREDITS);
    // Never replace these inodes: queued SCM_RIGHTS refer to them by identity.
    std::fs::create_dir(&root)?;
    for i in 0..count {
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(root.join(i.to_string()))?;
    }
    Ok(Some(root))
}

fn credit_paths(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths: Vec<_> = std::fs::read_dir(root)?.map(|entry| entry.map(|e| e.path())).collect::<io::Result<_>>()?;
    paths.sort_unstable();
    if !(1..=MAX_CREDITS).contains(&paths.len()) { return Err(invalid("invalid host WRITE credit roster")); }
    for path in &paths { open_credit(path)?; }
    Ok(paths)
}

fn verify_credit(credit: &File, paths: &[PathBuf]) -> io::Result<()> {
    let actual = credit.metadata()?;
    for path in paths {
        let probe = open_credit(path)?;
        let expected = probe.metadata()?;
        if actual.dev() != expected.dev() || actual.ino() != expected.ino() { continue; }
        // Independent description must conflict; the passed description must
        // own the exclusive lock (not a different owner of the same inode).
        match flock(&probe, FlockOperation::NonBlockingLockExclusive) {
            Err(rustix::io::Errno::WOULDBLOCK) => {},
            Err(error) => return Err(error.into()),
            Ok(()) => return Err(invalid("host WRITE credit was unlocked")),
        }
        flock(credit, FlockOperation::NonBlockingLockExclusive)?;
        return Ok(());
    }
    Err(invalid("host WRITE credit was not registered by this service"))
}

mod prefix;
const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(super) struct HostSelector {
    directory: PathBuf,
    import: File,
    credits: Option<Vec<PathBuf>>,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(super) fn private_directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(invalid("prepared selector service requires a private root directory"));
    }
    Ok(())
}

pub(super) fn root_peer(socket: &OwnedFd) -> io::Result<()> {
    if rustix::net::sockopt::socket_peercred(socket)?.uid.as_raw() == 0 {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "expected a root peer"))
}

impl HostSelector {
    pub(super) fn new(directory: PathBuf, import: File) -> io::Result<Self> {
        private_directory(&directory)?;
        let meta = directory.join("write").symlink_metadata()?;
        if !meta.file_type().is_socket() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
            return Err(invalid("prepared selector service requires a private root socket"));
        }
        let credits = if std::env::var_os("TIDEFS_EXPERIMENT_HOST_WRITE_RESERVE").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            Some(credit_paths(&directory.join(WRITE_CREDITS))?)
        } else { None };
        Ok(Self { directory, import, credits })
    }

    pub(super) fn has_credits(&self) -> bool { self.credits.is_some() }

    pub(super) fn reserve_prefix(&self) -> io::Result<Option<File>> {
        let Some(paths) = &self.credits else { return Ok(None); };
        for path in paths {
            let file = open_credit(path)?;
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Some(file)),
                Err(rustix::io::Errno::WOULDBLOCK) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(None)
    }

    pub(super) fn submit(&self, member: &File, plan: &PreparedSelectorIo) -> io::Result<PendingSeal> {
        let mut frame = [0; SIZE];
        frame[..4].copy_from_slice(&HEADER);
        frame[4..20].copy_from_slice(&plan.id.pool_guid);
        frame[20..36].copy_from_slice(&plan.id.device_guid);
        frame[36..36 + LEN].copy_from_slice(&plan.predecessor.encode(plan.id));
        frame[36 + LEN..].copy_from_slice(&plan.next.encode(plan.id));
        self.send_request("write", &frame, &[member.as_fd(), self.import.as_fd()])
    }

    fn send_request(&self, lane: &str, frame: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<PendingSeal> {
        let socket = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
        connect(&socket, &SocketAddrUnix::new(self.directory.join(lane))?)?;
        root_peer(&socket)?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !control.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(invalid("could not carry the member and import descriptors"));
        }
        let sent = sendmsg(&socket, &[IoSlice::new(frame)], &mut control, SendFlags::NOSIGNAL)?;
        if sent != frame.len() {
            return Err(invalid("incomplete prepared selector submission"));
        }
        Ok(PendingSeal { socket, deadline: Instant::now() + STATUS_TIMEOUT })
    }
}

/// One private connection carries one exact submitted attempt. A readable or
/// hung-up connection is only a wakeup, not a seal.
#[must_use]
#[derive(Debug)]
pub(super) struct PendingSeal {
    socket: OwnedFd,
    deadline: Instant,
}

impl AsFd for PendingSeal {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

impl PendingSeal {
    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(super) fn try_finish(&self) -> io::Result<Option<()>> {
        let mut status = [0; 4];
        let n = loop {
            match recv(&self.socket, &mut status[..], RecvFlags::TRUNC) {
                Ok((_, n)) => break n,
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) if Instant::now() < self.deadline => return Ok(None),
                Err(rustix::io::Errno::AGAIN) => return Err(io::ErrorKind::TimedOut.into()),
                Err(error) => return Err(error.into()),
            }
        };
        if n != status.len() {
            return Err(invalid("missing or malformed prepared selector completion"));
        }
        match i32::from_le_bytes(status) {
            0 => Ok(Some(())),
            errno @ 1..=4095 => Err(io::Error::from_raw_os_error(errno)),
            _ => Err(invalid("invalid prepared selector completion status")),
        }
    }
}

// Compatibility join for the caller that does not yet park its reply.
pub(crate) fn wait_ready(fd: BorrowedFd<'_>, deadline: Instant) -> io::Result<()> {
    let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = rustix::event::Timespec {
            tv_sec: left.as_secs() as _,
            tv_nsec: left.subsec_nanos().into(),
        };
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Ok(_) => return Ok(()), // a timeout must also run the terminal parser
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

enum WriteRequest {
    Select(PreparedSelectorIo),
    Prefix(prefix::PrefixRequest),
}

fn take_request(socket: &OwnedFd, credits: Option<&[PathBuf]>, reserve_enabled: bool) -> io::Result<(WriteRequest, File, File, Option<File>)> {
    let mut frame = [0; PREFIX_SIZE];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let message = recvmsg(socket, &mut [IoSliceMut::new(&mut frame)], &mut control,
        RecvFlags::CMSG_CLOEXEC)?;
    let pair = frame[..4] == PREFIX_PAIR;
    let prepares = message.bytes == PREFIX_SIZE && (pair || frame[..4] == PREFIX);
    if (reserve_enabled && prepares != credits.is_some()) || !(prepares || message.bytes == SIZE && frame[..4] == HEADER)
        || message.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC) {
        return Err(invalid("malformed prepared selector request"));
    }
    let mut messages = control.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut fds)) = messages.next() else {
        return Err(invalid("prepared selector requires member and import custody"));
    };
    let member = File::from(fds.next().ok_or_else(|| invalid("missing prepared selector member"))?);
    let import = File::from(fds.next().ok_or_else(|| invalid("missing prepared selector import claim"))?);
    let body = if prepares {
        Some(File::from(fds.next().ok_or_else(|| invalid("missing sealed checkpoint prefix"))?))
    } else { None };
    let credit = credits.map(|paths| {
        let file = File::from(fds.next().ok_or_else(|| invalid("missing host WRITE credit"))?);
        verify_credit(&file, paths)?;
        Ok::<_, io::Error>(file)
    }).transpose()?;
    if fds.next().is_some() {
        return Err(invalid("extra prepared selector descriptors"));
    }
    drop(fds);
    if messages.next().is_some() {
        return Err(invalid("extra prepared selector ancillary data"));
    }
    let ty = member.metadata()?.file_type();
    let access = rustix::fs::fcntl_getfl(&member)?;
    if (!ty.is_file() && !ty.is_block_device()) || access.intersects(rustix::fs::OFlags::APPEND)
        || !import.metadata()?.is_file()
    {
        return Err(invalid("invalid prepared selector descriptors"));
    }
    let id = BlockStoreIdentity {
        pool_guid: frame[4..20].try_into().expect("fixed Pool field"),
        device_guid: frame[20..36].try_into().expect("fixed member field"),
    };
    let predecessor = Choice::decode(frame[36..36 + LEN].try_into().expect("fixed predecessor field"), id)
        .ok_or_else(|| invalid("invalid prepared selector predecessor"))?;
    let next = Choice::decode(frame[36 + LEN..SIZE].try_into().expect("fixed successor field"), id)
        .ok_or_else(|| invalid("invalid prepared selector successor"))?;
    if next.receipt.is_none() || predecessor.successor(next.receipt) != Some(next) {
        return Err(invalid("prepared selector is not a canonical receipt successor"));
    }
    let plan = PreparedSelectorIo { id, predecessor, next };
    let request = match body {
        Some(body) => WriteRequest::Prefix(prefix::PrefixRequest::decode(plan, &frame[SIZE..], body, pair)?),
        None => WriteRequest::Select(plan),
    };
    Ok((request, member, import, credit))
}

fn serve_request(socket: &OwnedFd, credits: Option<&[PathBuf]>, reserve_enabled: bool) {
    if root_peer(socket).is_err()
        || rustix::net::sockopt::set_socket_timeout(socket, rustix::net::sockopt::Timeout::Recv,
            Some(REQUEST_TIMEOUT)).is_err()
    {
        return;
    }
    let outcome = take_request(socket, credits, reserve_enabled).and_then(|(request, mut member, import, credit)| {
        let result = match request {
            WriteRequest::Select(plan) => plan.write_and_seal(&member, Path::new("delegated member"))
                .map_err(|error| io::Error::other(error.to_string())),
            WriteRequest::Prefix(plan) => plan.write_and_seal(&mut member),
        };
        drop((member, import, credit));
        result
    });
    let status = outcome.map_or_else(|err| err.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error()), |()| 0);
    let _ = send(socket, &status.to_le_bytes(), SendFlags::NOSIGNAL | SendFlags::DONTWAIT);
}

// A worker can take only the sockets assigned from the host WRITE budget.
// A selector-only worker never drains a prefix, even when it is idle.
#[derive(Clone, Copy)]
struct WriteQueues<'a> {
    selector: Option<&'a OwnedFd>,
    prefix: Option<(&'a OwnedFd, &'a [PathBuf])>,
    reserve_enabled: bool,
}

fn serve(queues: WriteQueues<'_>) -> io::Result<()> {
    use rustix::event::{poll, PollFd, PollFlags};
    let first = queues.selector.or_else(|| queues.prefix.map(|(fd, _)| fd)).expect("one WRITE queue");
    let last = queues.prefix.map_or(first, |(fd, _)| fd);
    let mut fds = [PollFd::new(first, PollFlags::IN), PollFd::new(last, PollFlags::IN)];
    let count = if queues.selector.is_some() && queues.prefix.is_some() { 2 } else { 1 };
    loop {
        match poll(&mut fds[..count], None) {
            Err(rustix::io::Errno::INTR) => continue,
            outcome => { outcome?; }
        }
        let (ready, credits) = if let Some(fd) = queues.selector.filter(|_| fds[0].revents().contains(PollFlags::IN)) {
            (fd, None)
        } else if let Some((fd, paths)) = queues.prefix {
            (fd, Some(paths))
        } else { continue; };
        let socket = match accept_with(ready, SocketFlags::CLOEXEC) {
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
            outcome => outcome?,
        };
        serve_request(&socket, credits, queues.reserve_enabled);
    }
}

fn listen_private(directory: &Path) -> io::Result<OwnedFd> {
    listen_private_lane(directory, "write")
}

pub(super) fn listen_private_lane(directory: &Path, lane: &str) -> io::Result<OwnedFd> {
    private_directory(directory)?;
    let flags = SocketFlags::CLOEXEC | if lane == "read" { SocketFlags::empty() } else { SocketFlags::NONBLOCK };
    let listener = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None)?;
    let path = directory.join(lane);
    bind(&listener, &SocketAddrUnix::new(&path)?)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listen(&listener, 8)?;
    Ok(listener)
}

/// Hold one real provider request until a root-only fixture releases it.
#[cfg(any(test, feature = "root-sync-fault"))]
#[doc(hidden)]
pub fn held_selector_test_listener(directory: &Path) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    held_test_listener(directory, 1)
}

#[cfg(any(test, feature = "root-sync-fault"))]
pub(super) fn held_test_listener(directory: &Path, requests: usize) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let listener = listen_private(directory).unwrap();
    let (release, held) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        for _ in 0..requests {
            if held.recv_timeout(Duration::from_secs(8)).is_err() { break; }
            // Client has already sent the whole seqpacket. It keeps the
            // nonblocking completion fd until the owner consumes the result.
            let socket = accept_with(&listener, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK).unwrap();
            serve_request(&socket, None, false);
        }
    });
    (release, worker)
}

/// Run the experimental prepared-selector WRITE service in a private root directory.
/// It has one bounded host queue and no per-mount workers.
#[doc(hidden)]
pub fn run_host_selector(directory: &Path, workers: usize) -> io::Result<()> {
    if !(1..=16).contains(&workers) || rustix::process::geteuid().as_raw() != 0 {
        return Err(invalid("prepared selector service needs root and 1 to 16 workers"));
    }
    let protected = std::env::var_os("TIDEFS_EXPERIMENT_HOST_WRITE_PROTECT_SELECTOR").as_deref()
        == Some(std::ffi::OsStr::new("1"));
    if protected && (workers < 2 || std::env::var_os("TIDEFS_EXPERIMENT_HOST_WRITE_ADMISSION").is_none()) {
        return Err(invalid("protected selector needs prefix admission and at least two WRITE workers"));
    }
    let listener = listen_private(directory)?;
    let reserved = create_credits(directory)?.map(|root| -> io::Result<_> {
        Ok((listen_private_lane(directory, RESERVED_LANE)?, std::sync::Arc::new(credit_paths(&root)?)))
    }).transpose()?;
    let mut threads = Vec::with_capacity(workers);
    for id in 0..workers {
        let selector = (!protected || id == 0).then(|| listener.try_clone()).transpose()?;
        let prefix = match &reserved {
            Some((fd, paths)) if !protected || id != 0 => Some((fd.try_clone()?, std::sync::Arc::clone(paths))),
            _ => None,
        };
        let reserve_enabled = reserved.is_some();
        threads.push(std::thread::Builder::new().name(format!("tidefs-write-{id}"))
            .spawn(move || serve(WriteQueues {
                selector: selector.as_ref(),
                prefix: prefix.as_ref().map(|(fd, paths)| (fd, paths.as_slice())),
                reserve_enabled,
            }))?);
    }
    for thread in threads {
        thread.join().map_err(|_| io::Error::other("prepared selector worker panicked"))??;
    }
    Ok(())
}
