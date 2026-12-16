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
use std::fs::File;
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

mod prefix;
const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(super) struct HostSelector {
    directory: PathBuf,
    import: File,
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
        Ok(Self { directory, import })
    }

    pub(super) fn submit(&self, member: &File, plan: &PreparedSelectorIo) -> io::Result<PendingSeal> {
        let mut frame = [0; SIZE];
        frame[..4].copy_from_slice(&HEADER);
        frame[4..20].copy_from_slice(&plan.id.pool_guid);
        frame[20..36].copy_from_slice(&plan.id.device_guid);
        frame[36..36 + LEN].copy_from_slice(&plan.predecessor.encode(plan.id));
        frame[36 + LEN..].copy_from_slice(&plan.next.encode(plan.id));
        self.send_request(&frame, &[member.as_fd(), self.import.as_fd()])
    }

    fn send_request(&self, frame: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<PendingSeal> {
        let socket = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
        connect(&socket, &SocketAddrUnix::new(self.directory.join("write"))?)?;
        root_peer(&socket)?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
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

fn take_request(socket: &OwnedFd) -> io::Result<(WriteRequest, File, File)> {
    let mut frame = [0; PREFIX_SIZE];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let message = recvmsg(socket, &mut [IoSliceMut::new(&mut frame)], &mut control,
        RecvFlags::CMSG_CLOEXEC)?;
    let pair = frame[..4] == PREFIX_PAIR;
    let prepares = message.bytes == PREFIX_SIZE && (pair || frame[..4] == PREFIX);
    if !(prepares || message.bytes == SIZE && frame[..4] == HEADER)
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
    Ok((request, member, import))
}

fn serve_request(socket: &OwnedFd) {
    if root_peer(socket).is_err()
        || rustix::net::sockopt::set_socket_timeout(socket, rustix::net::sockopt::Timeout::Recv,
            Some(REQUEST_TIMEOUT)).is_err()
    {
        return;
    }
    let outcome = take_request(socket).and_then(|(request, mut member, import)| {
        let result = match request {
            WriteRequest::Select(plan) => plan.write_and_seal(&member, Path::new("delegated member"))
                .map_err(|error| io::Error::other(error.to_string())),
            WriteRequest::Prefix(plan) => plan.write_and_seal(&mut member),
        };
        drop((member, import));
        result
    });
    let status = outcome.map_or_else(|err| err.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error()), |()| 0);
    let _ = send(socket, &status.to_le_bytes(), SendFlags::NOSIGNAL | SendFlags::DONTWAIT);
}

fn serve(listener: &OwnedFd) -> io::Result<()> {
    loop {
        let socket = match accept_with(listener, SocketFlags::CLOEXEC) {
            Err(rustix::io::Errno::INTR) => continue,
            outcome => outcome?,
        };
        serve_request(&socket);
    }
}

fn listen_private(directory: &Path) -> io::Result<OwnedFd> {
    listen_private_lane(directory, "write")
}

pub(super) fn listen_private_lane(directory: &Path, lane: &str) -> io::Result<OwnedFd> {
    private_directory(directory)?;
    let listener = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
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
            serve_request(&socket);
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
    let listener = listen_private(directory)?;
    let mut threads = Vec::with_capacity(workers);
    for id in 0..workers {
        let fd = listener.try_clone()?;
        threads.push(std::thread::Builder::new().name(format!("tidefs-write-{id}"))
            .spawn(move || serve(&fd))?);
    }
    for thread in threads {
        thread.join().map_err(|_| io::Error::other("prepared selector worker panicked"))??;
    }
    Ok(())
}
