// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note

//! Private Linux trial: transfer a prepared raw append without selecting it.
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{fcntl_add_seals, fcntl_get_seals, fcntl_getfl, memfd_create, MemfdFlags, OFlags, SealFlags};
use rustix::net::{
    accept_with, bind, connect, listen, recv, recvmsg, send, sendmsg, socket_with, AddressFamily,
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType,
};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{raw_span, RawPositionedIo, POOL_LABEL_SIZE, RECORD_HEADER_LEN};

const MAX_BATCH: usize = 2 << 20;
const WIRE_BYTES: usize = 20;
const SEALED: SealFlags = SealFlags::WRITE.union(SealFlags::SHRINK).union(SealFlags::GROW).union(SealFlags::SEAL);

// Disposable QA only. Join accepted append jobs by the staging memfd's
// identity while it is still open on both sides. No wire or authority change.
#[derive(Clone, Copy, Debug)]
struct BodyId(u64, u64);

impl BodyId {
    fn of(body: &File) -> Option<Self> {
        body.metadata().ok().map(|meta| Self(meta.dev(), meta.ino()))
    }
}

impl std::fmt::Display for BodyId {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{}:{}", self.0, self.1)
    }
}

fn owner_status(id: Option<BodyId>, event: &str, value: i32) {
    if let Some(id) = id {
        eprintln!("qa-write-owner {id} {event} {value}");
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn root_peer(socket: &OwnedFd) -> io::Result<()> {
    if rustix::net::sockopt::socket_peercred(socket)?.uid.as_raw() != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn check_directory(directory: &Path) -> io::Result<()> {
    let meta = directory.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(invalid("shared WRITE needs a private root directory"));
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct HostWriteBatch {
    socket_path: PathBuf,
    import: File,
    trace: bool,
}

impl HostWriteBatch {
    pub(super) fn new(directory: &Path, import: File) -> io::Result<Self> {
        check_directory(directory)?;
        let socket_path = directory.join("write");
        let meta = socket_path.symlink_metadata()?;
        if !meta.file_type().is_socket() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
            return Err(invalid("shared WRITE needs a private root socket"));
        }
        Ok(Self { socket_path, import, trace: std::env::var_os("TIDEFS_QA_HOST_WRITE_TRACE").is_some() })
    }

    pub(super) fn post(&self, member: &File, offset: u64, bytes: &[u8]) -> io::Result<PostedWrite> {
        if !(RECORD_HEADER_LEN + 1..=MAX_BATCH).contains(&bytes.len()) {
            return Err(invalid("shared WRITE batch exceeds its byte bound"));
        }
        // Obtain listener credit before allocating the sealed staging file.
        let socket = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
        connect(&socket, &SocketAddrUnix::new(&self.socket_path)?)?;
        root_peer(&socket)?;
        let mut body = File::from(memfd_create("tidefs-write-batch", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
        body.write_all(bytes)?;
        fcntl_add_seals(&body, SEALED)?;
        let mut wire = [0; WIRE_BYTES];
        wire[..4].copy_from_slice(b"TWB1");
        wire[4..12].copy_from_slice(&offset.to_le_bytes());
        wire[12..20].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        let rights = [member.as_fd(), self.import.as_fd(), body.as_fd()];
        if !control.push(SendAncillaryMessage::ScmRights(&rights)) {
            return Err(invalid("shared WRITE needs three descriptors"));
        }
        let id = std::env::var_os("TIDEFS_QA_WRITE_STATUS").is_some().then(|| BodyId::of(&body)).flatten();
        let sent = sendmsg(&socket, &[IoSlice::new(&wire)], &mut control, SendFlags::NOSIGNAL);
        owner_status(id, "submit", sent.map_or_else(|errno| -errno.raw_os_error(), |n| n as i32));
        if sent? != wire.len() {
            return Err(invalid("incomplete shared WRITE submission"));
        }
        drop(body);
        if self.trace {
            eprintln!("qa-host-write-submitted {offset} {}", bytes.len());
        }
        Ok(PostedWrite { socket, deadline: Instant::now() + Duration::from_secs(30), offset, len: bytes.len(), trace: self.trace, id })
    }
}

#[derive(Debug)]
pub(super) struct PostedWrite {
    socket: OwnedFd,
    deadline: Instant,
    offset: u64,
    len: usize,
    trace: bool,
    id: Option<BodyId>,
}

impl PostedWrite {
    pub(super) fn completion(&self) -> (std::os::fd::BorrowedFd<'_>, Instant) {
        (self.socket.as_fd(), self.deadline)
    }

    pub(super) fn try_status(&self) -> io::Result<Option<()>> {
        if Instant::now() >= self.deadline {
            owner_status(self.id, "deadline", 0);
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut bytes = [0; 4];
        match recv(&self.socket, &mut bytes[..], RecvFlags::TRUNC) {
            Ok((_, 4)) => (),
            Ok((_, length)) => {
                owner_status(self.id, "length", length as i32);
                return Err(invalid("missing or malformed shared WRITE status"));
            }
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => return Ok(None),
            Err(error) => {
                owner_status(self.id, "recv-error", error.raw_os_error());
                return Err(error.into());
            }
        }
        let status = i32::from_le_bytes(bytes);
        owner_status(self.id, "status", status);
        match status {
            0 => {
                if self.trace {
                    eprintln!("qa-host-write-collected {} {}", self.offset, self.len);
                }
                Ok(Some(()))
            }
            errno @ 1..=4095 => Err(io::Error::from_raw_os_error(errno)),
            _ => Err(invalid("invalid shared WRITE status")),
        }
    }

    pub(super) fn wait_ready(&self) -> io::Result<()> {
        let mut fds = [PollFd::new(&self.socket, PollFlags::IN)];
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos().into() };
            match poll(&mut fds, Some(&timeout)) {
                Ok(0) | Err(rustix::io::Errno::INTR) => (),
                Ok(_) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Independent preparation carries no member or import descriptor.
#[doc(hidden)]
pub const BODY_BYTES: usize = 128 * 1024;

#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct BodyCodec {
    pub algorithm: u16,
    pub level: i16,
    pub min_savings: u32,
}

/// The connected socket remains the custody credit until status or EOF. The
/// worker sends exactly one status after dropping the received FDs.
#[doc(hidden)]
pub struct PostedBody {
    socket: OwnedFd,
    output: File,
    deadline: Instant,
}

impl PostedBody {
    pub fn readiness(&self) -> (std::os::fd::BorrowedFd<'_>, Instant) {
        (self.socket.as_fd(), self.deadline)
    }

    pub fn try_collect(&self) -> io::Result<Option<Vec<u8>>> {
        let mut status = [0; 4];
        match recv(&self.socket, &mut status[..], RecvFlags::TRUNC) {
            Ok((_, 4)) if status == [0; 4] => read_sealed(&self.output, 2..=BODY_BYTES + 2).map(Some),
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => Ok(None),
            Ok(_) => Err(invalid("shared WRITE preparation failed")),
            Err(error) => Err(error.into()),
        }
    }
}

#[doc(hidden)]
pub fn post_host_write_body(directory: &Path, input: &[u8], codec: BodyCodec) -> io::Result<PostedBody> {
    if input.len() != BODY_BYTES {
        return Err(invalid("shared WRITE preparation requires a full body"));
    }
    check_directory(directory)?;
    let socket = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
    connect(&socket, &SocketAddrUnix::new(directory.join("write"))?)?;
    root_peer(&socket)?;
    let image = File::from(memfd_create("tidefs-write-input", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
    image.write_all_at(input, 0)?;
    fcntl_add_seals(&image, SEALED)?;
    let output = File::from(memfd_create("tidefs-write-output", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
    let mut wire = [0; WIRE_BYTES];
    wire[..4].copy_from_slice(b"TWP1");
    wire[4..6].copy_from_slice(&codec.algorithm.to_le_bytes());
    wire[6..8].copy_from_slice(&codec.level.to_le_bytes());
    wire[8..12].copy_from_slice(&codec.min_savings.to_le_bytes());
    let mut buffer = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut buffer);
    let rights = [image.as_fd(), output.as_fd()];
    if !control.push(SendAncillaryMessage::ScmRights(&rights))
        || sendmsg(&socket, &[IoSlice::new(&wire)], &mut control, SendFlags::NOSIGNAL)? != wire.len() {
        return Err(invalid("incomplete shared WRITE preparation submission"));
    }
    Ok(PostedBody { socket, output, deadline: Instant::now() + Duration::from_secs(2) })
}

fn read_sealed(file: &File, allowed: std::ops::RangeInclusive<usize>) -> io::Result<Vec<u8>> {
    if !fcntl_get_seals(file)?.contains(SEALED) {
        return Err(invalid("unsealed shared WRITE body"));
    }
    let len = usize::try_from(file.metadata()?.len()).map_err(|_| invalid("invalid body length"))?;
    if !allowed.contains(&len) {
        return Err(invalid("shared WRITE body exceeds its byte bound"));
    }
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(bytes)
}

fn prepare(wire: &[u8; WIRE_BYTES], input: File, output: File,
    encode: impl FnOnce(BodyCodec, &[u8]) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    if wire[12..] != [0; 8] || !fcntl_get_seals(&output)?.is_empty() || output.metadata()?.len() != 0 {
        return Err(invalid("invalid shared WRITE preparation frame"));
    }
    let codec = BodyCodec {
        algorithm: u16::from_le_bytes(wire[4..6].try_into().unwrap()),
        level: i16::from_le_bytes(wire[6..8].try_into().unwrap()),
        min_savings: u32::from_le_bytes(wire[8..12].try_into().unwrap()),
    };
    let input = read_sealed(&input, BODY_BYTES..=BODY_BYTES)?;
    let result = encode(codec, &input)?;
    if std::env::var_os("TIDEFS_QA_HOST_WRITE_TRACE").is_some() {
        eprintln!("qa-successor-worker {:?} {} {}", std::thread::current().name(), input.len(), result.len());
    }
    if !(2..=BODY_BYTES + 2).contains(&result.len()) {
        return Err(invalid("invalid shared WRITE result length"));
    }
    output.write_all_at(&result, 0)?;
    fcntl_add_seals(&output, SEALED)?;
    Ok(())
}

struct StatusTrial {
    accept: Option<u64>,
    id: Option<BodyId>,
    suppressed: bool,
}

impl StatusTrial {
    fn emit(&self, event: &str, value: i32) {
        if let Some(accept) = self.accept {
            match self.id {
                Some(id) => eprintln!("qa-write-worker {accept} {id} {event} {value}"),
                None => eprintln!("qa-write-worker {accept} - {event} {value}"),
            }
        }
    }

    fn suppress_after_write(&mut self, member: &std::fs::Metadata) {
        if self.accept.is_none() {
            return;
        }
        let (Some(target), Some(arm)) = (std::env::var_os("TIDEFS_QA_WRITE_STATUS_MEMBER"),
            std::env::var_os("TIDEFS_QA_WRITE_STATUS_ARM")) else { return; };
        if std::fs::metadata(target).is_ok_and(|meta| meta.dev() == member.dev() && meta.ino() == member.ino()) {
            self.suppressed = std::fs::remove_file(arm).is_ok();
        }
    }
}

fn transfer(socket: &OwnedFd, trial: &mut StatusTrial, encode: impl FnOnce(BodyCodec, &[u8]) -> io::Result<Vec<u8>>) -> io::Result<()> {
    root_peer(socket)?;
    rustix::net::sockopt::set_socket_timeout(socket, rustix::net::sockopt::Timeout::Recv,
        Some(Duration::from_secs(2)))?;
    let mut wire = [0; WIRE_BYTES];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let message = recvmsg(socket, &mut [IoSliceMut::new(&mut wire)], &mut control, RecvFlags::CMSG_CLOEXEC)?;
    if message.bytes != wire.len() || !matches!(&wire[..4], b"TWB1" | b"TWP1")
        || message.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC) {
        return Err(invalid("malformed shared WRITE batch"));
    }
    let mut ancillary = control.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut rights)) = ancillary.next() else {
        return Err(invalid("shared WRITE descriptors missing"));
    };
    let mut next = || rights.next().map(File::from).ok_or_else(|| invalid("shared WRITE descriptor missing"));
    let first = next()?;
    let second = next()?;
    if &wire[..4] == b"TWP1" {
        if rights.next().is_some() || ancillary.next().is_some() {
            return Err(invalid("extra shared WRITE preparation descriptors"));
        }
        return prepare(&wire, first, second, encode);
    }
    let (member, import, body) = (first, second, next()?);
    if trial.accept.is_some() {
        trial.id = BodyId::of(&body);
        trial.emit("frame", 0);
    }
    if rights.next().is_some() || ancillary.next().is_some() {
        return Err(invalid("extra shared WRITE descriptors"));
    }
    let offset = u64::from_le_bytes(wire[4..12].try_into().expect("fixed offset field"));
    let len = u64::from_le_bytes(wire[12..20].try_into().expect("fixed length field"));
    let meta = member.metadata()?;
    let access = fcntl_getfl(&member)?;
    if !meta.is_file() || !import.metadata()?.is_file() || access & OFlags::ACCMODE != OFlags::RDWR
        || access.intersects(OFlags::APPEND | OFlags::DIRECT)
        || offset < raw_span::DATA_START || len <= RECORD_HEADER_LEN as u64 || len > MAX_BATCH as u64
        || offset.checked_add(len).is_none_or(|end| end > meta.len().saturating_sub(POOL_LABEL_SIZE as u64))
        || !fcntl_get_seals(&body)?.contains(SEALED) || body.metadata()?.len() != len {
        return Err(invalid("invalid shared WRITE batch or descriptors"));
    }
    let mut bytes = vec![0; len as usize];
    body.read_exact_at(&mut bytes, 0)?;
    if !bytes.ends_with(&[0; RECORD_HEADER_LEN]) {
        return Err(invalid("shared WRITE batch needs the exact stop header"));
    }
    // Never retry a short transfer. Keep the claim through the last possible
    // member operation, then drop every descriptor before reporting status.
    let result = RawPositionedIo::SingleAttempt.write_at(&member, &bytes, offset);
    drop((member, import, body));
    if result.is_ok() {
        trial.suppress_after_write(&meta);
    }
    result
}

fn serve(listener: &OwnedFd, encode: &impl Fn(BodyCodec, &[u8]) -> io::Result<Vec<u8>>) -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_ACCEPT: AtomicU64 = AtomicU64::new(1);
    let trace = std::env::var_os("TIDEFS_QA_WRITE_STATUS").is_some();
    loop {
        let socket = match accept_with(listener, SocketFlags::CLOEXEC) {
            Err(rustix::io::Errno::INTR) => continue,
            result => result?,
        };
        let mut trial = StatusTrial {
            accept: trace.then(|| NEXT_ACCEPT.fetch_add(1, Ordering::Relaxed)), id: None, suppressed: false,
        };
        if trace {
            let pid = rustix::net::sockopt::socket_peercred(&socket).map_or(0, |peer| peer.pid.as_raw_nonzero().get());
            trial.emit("accept-pid", pid);
        }
        let status = transfer(&socket, &mut trial, encode).map_or_else(|error| error.raw_os_error().unwrap_or(5), |()| 0);
        trial.emit("transfer", status);
        if trial.suppressed {
            trial.emit("suppressed", 0);
        } else {
            let sent = send(&socket, &status.to_le_bytes(), SendFlags::DONTWAIT | SendFlags::NOSIGNAL);
            trial.emit("send", sent.map_or_else(|errno| -errno.raw_os_error(), |n| n as i32));
        }
    }
}

/// Private service for the prepared-batch experiment. It does not own Pool publication.
#[doc(hidden)]
pub fn run_host_write_batch(directory: &Path, workers: usize) -> io::Result<()> {
    run_host_write_batch_with_body(directory, workers, |_, _| Err(io::ErrorKind::Unsupported.into()))
}

#[doc(hidden)]
pub fn run_host_write_batch_with_body(directory: &Path, workers: usize,
    encode: impl Fn(BodyCodec, &[u8]) -> io::Result<Vec<u8>> + Send + Sync + 'static,
) -> io::Result<()> {
    if !(1..=16).contains(&workers) || rustix::process::geteuid().as_raw() != 0 {
        return Err(invalid("shared WRITE needs root and 1 to 16 workers"));
    }
    check_directory(directory)?;
    let path = directory.join("write");
    let listener = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
    bind(&listener, &SocketAddrUnix::new(&path)?)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listen(&listener, 8)?;
    let encode = std::sync::Arc::new(encode);
    let mut threads = Vec::with_capacity(workers);
    for id in 0..workers {
        let fd = listener.try_clone()?;
        let encode = encode.clone();
        threads.push(std::thread::Builder::new().name(format!("tidefs-write-{id}"))
            .spawn(move || serve(&fd, &*encode))?);
    }
    for thread in threads {
        thread.join().map_err(|_| io::Error::other("shared WRITE worker panicked"))??;
    }
    Ok(())
}
