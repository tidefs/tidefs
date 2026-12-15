// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded host foreground workers. Members and import claims are lent, never
//! opened by path in the worker. The caller retains all selection authority.

use std::fs::{File, Permissions};
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use rustix::fs::{fcntl_add_seals, fcntl_get_seals, fcntl_getfl, memfd_create, MemfdFlags, OFlags, SealFlags};
use rustix::net::{connect, recvmsg, sendmsg, socket_with, AddressFamily, RecvAncillaryBuffer,
    RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage,
    SendFlags, SocketAddrUnix, SocketFlags, SocketType};
use rustix::pipe::{pipe_with, splice, PipeFlags, SpliceFlags};

mod verifier;
pub use verifier::run as run_verifier;

pub(crate) enum UnitVerification {
    Inline,
    Pending,
    Hash([u8; 32]),
}

const MANIFEST_MAGIC: [u8; 4] = *b"TMR1";
const FILE_MAGIC: [u8; 4] = *b"TFR1";
const UNIT_MAGIC: [u8; 4] = *b"TUR1";
pub(crate) const UNIT_PREFIX: usize = 44;
pub(crate) const UNIT_BYTES: usize = 128 << 10;
pub(crate) const GROUP_BYTES: usize = 1 << 20;
const UNIT_HEAD: usize = crate::RECORD_HEADER_LEN + UNIT_PREFIX + UNIT_BYTES;
const UNIT_TAIL: usize = crate::record_wire::RECORD_FOOTER_LEN + crate::record_wire::INTEGRITY_TRAILER_V2_LEN;
const READ_LANE: &str = "manifest-read";
const CUSTODY_LANE: &str = "manifest-read-custody";
const MAX_SMALL_FRAME: usize = 9 * 1024;
const MAX_FILE_FRAME: usize = 132 * 1024;
const REQUEST_BYTES: usize = 4 + 2 * 12;
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);
const APPEND_MAGIC: [u8; 4] = *b"TAW1";
const APPEND_REQUEST_BYTES: usize = 16;
pub(crate) const MAX_APPEND: usize = 512 * 1024;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn root_peer(stream: &UnixStream) -> io::Result<()> {
    if rustix::net::sockopt::socket_peercred(stream)?.uid.as_raw() == 0 {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "host I/O requires a root peer"))
}

fn private_directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(invalid("host I/O directory must be private and root-owned"))
}

fn immutable_seals() -> SealFlags {
    SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL
}

#[derive(Clone, Copy)]
pub(crate) enum FrameReadKind {
    Manifest,
    File,
    FirstUnit,
    UnitWindow { first: u8, count: u8 },
}

impl FrameReadKind {
    fn magic(self) -> [u8; 4] {
        match self {
            Self::Manifest => MANIFEST_MAGIC,
            Self::File => FILE_MAGIC,
            Self::FirstUnit => UNIT_MAGIC,
            Self::UnitWindow { first, count } => [b'T', b'W', b'0' + first, b'0' + count],
        }
    }

    fn checked_len(self, ranges: [(u64, usize); 2]) -> io::Result<usize> {
        // Both requests start with a small receipt. Only File allows a
        // full data frame as the second range. Total output stays bounded.
        let payload_max = match self {
            Self::Manifest => MAX_SMALL_FRAME,
            Self::File | Self::FirstUnit | Self::UnitWindow { .. } => MAX_FILE_FRAME,
        };
        for ((offset, len), max) in ranges.into_iter().zip([MAX_SMALL_FRAME, payload_max]) {
            if !(1..=max).contains(&len) || offset > i64::MAX as u64 - len as u64 {
                return Err(invalid("host read range outside the admitted bound"));
            }
        }
        Ok(ranges[0].1 + ranges[1].1 + self.unit_ranges(ranges)?.into_iter().flatten()
            .map(|(_, len)| len).sum::<usize>())
    }

    pub(crate) fn unit_head_len(self) -> Option<usize> {
        match self {
            Self::FirstUnit => Some(UNIT_HEAD),
            Self::UnitWindow { .. } => Some(crate::RECORD_HEADER_LEN + UNIT_PREFIX),
            _ => None,
        }
    }

    fn unit_ranges(self, ranges: [(u64, usize); 2]) -> io::Result<[Option<(u64, usize)>; 2]> {
        let Some(head) = self.unit_head_len() else { return Ok([None, None]); };
        let invalid_geometry = || invalid("host unit range has the wrong geometry");
        let (offset, len) = ranges[1];
        let prefix = offset.checked_add((crate::RECORD_HEADER_LEN + UNIT_PREFIX) as u64)
            .ok_or_else(invalid_geometry)?;
        let tail = prefix.checked_add(GROUP_BYTES as u64).ok_or_else(invalid_geometry)?;
        if len != head || tail > i64::MAX as u64 - UNIT_TAIL as u64 {
            return Err(invalid_geometry());
        }
        let window = if let Self::UnitWindow { first, count } = self {
            let (first, count) = (usize::from(first), usize::from(count));
            if !matches!(count, 1 | 4) || first + count > GROUP_BYTES / UNIT_BYTES {
                return Err(invalid_geometry());
            }
            Some((prefix + (first * UNIT_BYTES) as u64, count * UNIT_BYTES))
        } else {
            None
        };
        Ok([window, Some((tail, UNIT_TAIL))])
    }
}

#[derive(Debug)]
struct HostStatus {
    stream: UnixStream,
    bytes: [u8; 4],
    received: usize,
}

impl HostStatus {
    fn new(stream: UnixStream) -> Self {
        Self { stream, bytes: [0; 4], received: 0 }
    }

    fn poll(&mut self) -> io::Result<Option<()>> {
        while self.received < self.bytes.len() {
            match self.stream.read(&mut self.bytes[self.received..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => self.received += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        match i32::from_le_bytes(self.bytes) {
            0 => Ok(Some(())),
            errno if errno > 0 => Err(io::Error::from_raw_os_error(errno)),
            _ => Err(invalid("invalid host I/O status")),
        }
    }

    fn read_until(&mut self, timeout: Duration) -> io::Result<Option<()>> {
        let deadline = std::time::Instant::now() + timeout;
        self.stream.set_nonblocking(false)?;
        while self.received < self.bytes.len() {
            let wait = deadline.saturating_duration_since(std::time::Instant::now());
            if wait.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            self.stream.set_read_timeout(Some(wait))?;
            match self.stream.read(&mut self.bytes[self.received..]) {
                Ok(0) => return Ok(None),
                Ok(count) => self.received += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(io::ErrorKind::TimedOut.into()),
                Err(error) => return Err(error),
            }
        }
        Ok(Some(()))
    }
}

/// One submitted read. The socket becomes readable only after the worker
/// drops its member, import lock and output descriptors. The import lock
/// protects takeover even if the submitting owner exits without polling.
pub struct PendingReadFrames {
    status: HostStatus,
    output: File,
    len: usize,
    verification: Option<verifier::PendingHash>,
    custody: Option<ReadCustody>,
}

struct ReadCustody {
    reader: File,
    status_lost: bool,
    released: bool,
}

impl ReadCustody {
    fn poll(&mut self) -> io::Result<Option<()>> {
        loop {
            match self.reader.read(&mut [0]) {
                Ok(0) => { self.released = true; return Ok(Some(())); }
                Ok(_) => return Err(invalid("bytes on hosted read custody pipe")),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }
}

impl PendingReadFrames {
    /// Register this descriptor until the reply or EOF has been consumed.
    pub fn readiness(&self) -> BorrowedFd<'_> {
        if let Some(custody) = self.custody.as_ref().filter(|custody| custody.status_lost) {
            return custody.reader.as_fd();
        }
        self.verification.as_ref().map_or_else(|| self.status.stream.as_fd(), verifier::PendingHash::readiness)
    }

    /// Drain the descriptor handoff up to the supplied deadline.
    pub fn drain(&mut self, timeout: Duration) -> io::Result<()> {
        self.status.read_until(timeout).map(|_| ())
    }

    pub(crate) fn has_terminal_status(&self) -> bool {
        self.custody.as_ref().map_or_else(
            || self.status.received == self.status.bytes.len(),
            |custody| custody.released,
        )
    }

    fn poll_status(&mut self) -> io::Result<Option<()>> {
        let result = self.status.poll();
        let Some(custody) = &mut self.custody else { return result; };
        if self.status.received == self.status.bytes.len() {
            match custody.poll() {
                Ok(Some(())) => (),
                Ok(None) => {
                    custody.status_lost = true;
                    return Err(invalid("host status preceded custody release"));
                }
                Err(error) => return Err(error),
            }
        } else if result.is_err() {
            custody.status_lost = true;
        }
        result
    }

    pub(crate) fn poll_retired(&mut self) -> io::Result<Option<()>> {
        if let Some(hash) = &mut self.verification {
            return hash.poll().map(|status| status.map(|_| ()));
        }
        let status_lost = self.custody.as_ref().is_some_and(|custody| custody.status_lost);
        if !status_lost {
            let result = self.poll_status();
            if !self.custody.as_ref().is_some_and(|custody| custody.status_lost) {
                return result;
            }
        }
        let custody = self.custody.as_mut().expect("lost status has an independent custody pipe");
        custody.poll()
    }

    pub(crate) fn poll_unit_verification(&mut self, receipt: usize) -> io::Result<UnitVerification> {
        if let Some(hash) = &mut self.verification {
            return Ok(hash.poll()?.map_or(UnitVerification::Pending, UnitVerification::Hash));
        }
        let Some(service) = verifier::Verifier::selected()? else { return Ok(UnitVerification::Inline); };
        if self.poll_status()?.is_none() {
            return Ok(UnitVerification::Pending);
        }
        // The helper may not see unsealed data. The owner checks again when
        // mapping for its own receipt, framing and final reply checks.
        if !fcntl_get_seals(&self.output)?.contains(immutable_seals()) {
            return Err(invalid("verification requires permanently sealed output"));
        }
        self.verification = Some(service.post(&self.output, self.len, receipt)?);
        Ok(UnitVerification::Pending)
    }

    pub(crate) fn poll_mapped(&mut self) -> io::Result<Option<tidefs_linux_fsverity::SealedReadMap>> {
        if self.poll_status()?.is_none() {
            return Ok(None);
        }
        tidefs_linux_fsverity::SealedReadMap::new(&self.output, self.len).map(Some)
    }

    /// Receive both exact frames, with no retry on media when custody was lent.
    pub fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.poll_status()?.is_none() {
            return Ok(None);
        }
        if !fcntl_get_seals(&self.output)?.contains(immutable_seals()) || self.output.metadata()?.len() != self.len as u64 {
            return Err(invalid("host read output is not sealed at the exact size"));
        }
        let mut frames = vec![0; self.len];
        self.output.read_exact_at(&mut frames, 0)?;
        Ok(Some(frames))
    }
}

/// Submit two already selected physical frames on the same member. A full
/// socket backlog fails without transferring custody; no caller waits here.
pub(crate) fn post(
    directory: &Path, member: &File, import_fence: &File, kind: FrameReadKind,
    ranges: [(u64, usize); 2],
) -> io::Result<PendingReadFrames> {
    let len = kind.checked_len(ranges)?;
    let track_custody = std::env::var_os("TIDEFS_EXPERIMENT_HOST_READ_CUSTODY").is_some_and(|value| value == "1");
    let lane = if track_custody { CUSTODY_LANE } else { READ_LANE };
    let stream = connect_lane(directory, lane)?;
    let output: File = memfd_create("tidefs-read-output", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();
    let mut request = [0; REQUEST_BYTES];
    request[..4].copy_from_slice(&kind.magic());
    for (row, (offset, len)) in request[4..].chunks_exact_mut(12).zip(ranges) {
        row[..8].copy_from_slice(&offset.to_le_bytes());
        row[8..].copy_from_slice(&(len as u32).to_le_bytes());
    }
    // A positive short send may already have handed off the descriptors.
    // Let the server observe the incomplete request and retire its custody.
    let rights = [member.as_fd(), import_fence.as_fd(), output.as_fd()];
    let (sent, custody) = if track_custody {
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        // Linux installs an in-order prefix on truncation. No worker can
        // receive a member through this transfer without the writer first.
        let sent = send_request(&stream, &request, [writer.as_fd(), rights[0], rights[1], rights[2]])?;
        drop(writer);
        (sent, Some(ReadCustody { reader: reader.into(), status_lost: false, released: false }))
    } else {
        (send_request(&stream, &request, rights)?, None)
    };
    if sent != request.len() {
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }
    Ok(PendingReadFrames { status: HostStatus::new(stream), output, len, verification: None, custody })
}

#[derive(Default)]
struct ReadCopyPipe {
    idle: Option<(OwnedFd, OwnedFd)>,
    reuse: bool,
}

impl ReadCopyPipe {
    fn copy(&mut self, member: &File, output: &File, ranges: impl IntoIterator<Item = (u64, usize)>) -> io::Result<()> {
        let pipe = match self.idle.take() {
            Some(pipe) => pipe,
            None => pipe_with(PipeFlags::CLOEXEC)?,
        };
        // A short or failed copy can leave pages in the pipe. Owning it
        // locally until success drops both ends on every error path.
        copy_frames(member, output, ranges, &pipe)?;
        if self.reuse {
            self.idle = Some(pipe);
        }
        Ok(())
    }
}

fn copy_frames(member: &File, output: &File, ranges: impl IntoIterator<Item = (u64, usize)>,
               (pipe_in, pipe_out): &(OwnedFd, OwnedFd)) -> io::Result<()> {
    let mut dest = 0;
    for (mut offset, mut left) in ranges {
        while left > 0 {
            let count = splice(member, Some(&mut offset), pipe_out, None, left, SpliceFlags::empty())?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let mut pipe_bytes = count;
            while pipe_bytes > 0 {
                let written = splice(pipe_in, None, output, Some(&mut dest), pipe_bytes, SpliceFlags::empty())?;
                if written == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                pipe_bytes -= written;
            }
            left -= count;
        }
    }
    fcntl_add_seals(output, immutable_seals())?;
    Ok(())
}

struct ReadOffer<const SIZE: usize> {
    request: [u8; SIZE],
    files: [File; 3],
    custody: Option<File>,
}

fn receive_request<const SIZE: usize>(stream: &mut UnixStream, tracked: bool) -> io::Result<ReadOffer<SIZE>> {
    let mut request = [0; SIZE];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let rx = recvmsg(&*stream, &mut [IoSliceMut::new(&mut request)], &mut ancillary, RecvFlags::CMSG_CLOEXEC)?;
    let mut files = ancillary.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(files) => Some(files),
        _ => None,
    }).flatten().map(File::from);
    // Declare the writer before the supplied files so error unwinding drops
    // it last, including after a truncated receive or a short request body.
    let custody = if tracked { files.next() } else { None };
    let rights = [files.next(), files.next(), files.next()];
    if (tracked && custody.is_none()) || files.next().is_some()
        || rx.bytes == 0 || rx.flags.intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
    {
        return Err(invalid("truncated host I/O request"));
    }
    let [Some(member), Some(fence), Some(output)] = rights else {
        return Err(invalid("missing host I/O descriptor"));
    };
    stream.read_exact(&mut request[rx.bytes..])?;
    Ok(ReadOffer { request, files: [member, fence, output], custody })
}

fn serve_request(stream: &mut UnixStream, pipe: &mut ReadCopyPipe) -> io::Result<()> {
    let ReadOffer { request, files, .. } = receive_request::<REQUEST_BYTES>(stream, false)?;
    copy_request(request, files, pipe)
}

fn serve_with_custody(stream: &mut UnixStream, pipe: &mut ReadCopyPipe) -> io::Result<()> {
    let ReadOffer { request, files, custody } = receive_request::<REQUEST_BYTES>(stream, true)?;
    // The per-request writer is never copied or written to. The synchronous
    // copy and its member, fence and output descriptors must end first.
    let result = copy_request(request, files, pipe);
    drop(custody);
    result
}

fn copy_request(request: [u8; REQUEST_BYTES], [member, _fence, output]: [File; 3], pipe: &mut ReadCopyPipe) -> io::Result<()> {
    let kind = match request[..4].try_into().unwrap() {
        MANIFEST_MAGIC => FrameReadKind::Manifest,
        FILE_MAGIC => FrameReadKind::File,
        UNIT_MAGIC => FrameReadKind::FirstUnit,
        [b'T', b'W', first @ b'0'..=b'7', count @ (b'1' | b'4')] => {
            FrameReadKind::UnitWindow { first: first - b'0', count: count - b'0' }
        }
        _ => return Err(invalid("unknown host read request")),
    };
    let mut ranges = [(0, 0); 2];
    for ((offset, len), row) in ranges.iter_mut().zip(request[4..].chunks_exact(12)) {
        *offset = u64::from_le_bytes(row[..8].try_into().unwrap());
        *len = u32::from_le_bytes(row[8..].try_into().unwrap()) as usize;
    }
    kind.checked_len(ranges)?;
    let member_kind = member.metadata()?.file_type();
    if !(member_kind.is_file() || member_kind.is_block_device())
        || fcntl_getfl(&member)?.intersects(OFlags::WRONLY | OFlags::RDWR | OFlags::PATH)
        || output.metadata()?.len() != 0 || !fcntl_get_seals(&output)?.is_empty()
    {
        return Err(invalid("unexpected host read descriptor rights"));
    }
    pipe.copy(&member, &output, ranges.into_iter().chain(kind.unit_ranges(ranges)?.into_iter().flatten()))
}

/// Serve a single host endpoint, shared by every Pool process that connects.
/// The kernel backlog and this fixed worker count bound unconsumed requests.
pub fn run(directory: &Path, workers: usize) -> io::Result<()> {
    type Handler = fn(&mut UnixStream, &mut ReadCopyPipe) -> io::Result<()>;
    let (lane, serve): (_, Handler) = if std::env::var_os("TIDEFS_EXPERIMENT_HOST_READ_CUSTODY").is_some_and(|value| value == "1") {
        (CUSTODY_LANE, serve_with_custody)
    } else {
        (READ_LANE, serve_request)
    };
    let reuse = std::env::var_os("TIDEFS_EXPERIMENT_HOST_READ_SPLICE_REUSE").is_some_and(|value| value == "1");
    run_lane(directory, lane, workers, || {
        let mut pipe = ReadCopyPipe { idle: None, reuse };
        move |stream: &mut UnixStream| serve(stream, &mut pipe)
    })
}

/// The append transfer has its own listener and workers, never the host read queue.
pub fn run_append(directory: &Path, workers: usize) -> io::Result<()> {
    run_lane(directory, "append-write", workers, || serve_append)
}

fn run_lane<F>(directory: &Path, lane: &str, workers: usize,
               start_worker: impl Fn() -> F + Sync) -> io::Result<()>
where
    F: FnMut(&mut UnixStream) -> io::Result<()>,
{
    private_directory(directory)?;
    if !(1..=16).contains(&workers) || rustix::process::geteuid().as_raw() != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "host I/O needs root and 1..=16 workers"));
    }
    let path = directory.join(lane);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(path, Permissions::from_mode(0o600))?;
    std::thread::scope(|scope| {
        let mut lanes = Vec::with_capacity(workers);
        for _ in 0..workers {
            lanes.push(scope.spawn(|| -> io::Result<()> {
                let mut serve = start_worker();
                loop {
                    let (mut stream, _) = match listener.accept() {
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        accepted => accepted?,
                    };
                    if root_peer(&stream).is_err()
                        || stream.set_read_timeout(Some(FRAME_TIMEOUT)).is_err()
                        || stream.set_write_timeout(Some(FRAME_TIMEOUT)).is_err()
                    {
                        continue;
                    }
                    // The lane's handler drops all received descriptors before its reply.
                    let status = match serve(&mut stream) {
                        Ok(()) => 0,
                        Err(error) => error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error()),
                    };
                    let _ = stream.write_all(&status.to_le_bytes());
                }
            }));
        }
        for lane in lanes {
            lane.join().map_err(|_| io::Error::other("host I/O worker panicked"))??;
        }
        Ok(())
    })
}

fn connect_lane(directory: &Path, lane: &str) -> io::Result<UnixStream> {
    let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
    connect(&fd, &SocketAddrUnix::new(directory.join(lane))?)?;
    let stream = UnixStream::from(fd);
    root_peer(&stream)?;
    Ok(stream)
}

fn send_request<const RIGHTS: usize>(stream: &UnixStream, request: &[u8], files: [BorrowedFd<'_>; RIGHTS]) -> io::Result<usize> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if !ancillary.push(SendAncillaryMessage::ScmRights(&files)) {
        return Err(invalid("host I/O descriptors do not fit"));
    }
    Ok(sendmsg(stream, &[IoSlice::new(request)], &mut ancillary, SendFlags::NOSIGNAL)?)
}

#[derive(Debug)]
pub(crate) struct AppendWriter {
    pub(crate) directory: std::path::PathBuf,
    pub(crate) import_fence: std::sync::Weak<File>,
}

pub(crate) enum AppendTransfer {
    NotSent,
    Posted(io::Result<()>),
}

impl AppendWriter {
    pub(crate) fn transfer(&self, member: &File, offset: u64, bytes: &[u8]) -> AppendTransfer {
        match self.post(member, offset, bytes) {
            Ok(None) => AppendTransfer::NotSent,
            Ok(Some(pending)) => AppendTransfer::Posted(pending.wait(Duration::from_secs(5))),
            Err(error) => AppendTransfer::Posted(Err(error)),
        }
    }

    // Only the bytes and physical custody leave this owner. Ok(None) means
    // definitely unsent; a posting error cannot authorize a local write.
    pub(crate) fn post(&self, member: &File, offset: u64, bytes: &[u8]) -> io::Result<Option<PendingAppend>> {
        let Some(fence) = self.import_fence.upgrade() else { return Ok(None); };
        let stage = (|| -> io::Result<_> {
            if !(1..=MAX_APPEND).contains(&bytes.len()) || offset.checked_add(bytes.len() as u64).is_none() {
                return Err(invalid("invalid host append bounds"));
            }
            let stream = connect_lane(&self.directory, "append-write")?;
            let input: File = memfd_create("tidefs-append-input", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();
            input.write_all_at(bytes, 0)?;
            fcntl_add_seals(&input, immutable_seals())?;
            Ok((stream, input))
        })();
        let Ok((stream, input)) = stage else { return Ok(None); };
        let mut request = [0; APPEND_REQUEST_BYTES];
        request[..4].copy_from_slice(&APPEND_MAGIC);
        request[4..12].copy_from_slice(&offset.to_le_bytes());
        request[12..].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        if send_request(&stream, &request, [member.as_fd(), fence.as_fd(), input.as_fd()])? != request.len() {
            return Err(invalid("partial host append request"));
        }
        Ok(Some(PendingAppend(HostStatus::new(stream))))
    }
}

/// The connected socket stands only for the transfer, never a durability
/// witness. A status is sent after the worker drops its raw descriptors.
#[must_use = "a posted append must be collected or its owner fenced"]
#[derive(Debug)]
pub struct PendingAppend(HostStatus);

impl PendingAppend {
    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.0.stream.as_fd()
    }

    pub fn poll(&mut self) -> io::Result<Option<()>> {
        self.0.poll()
    }

    fn wait(mut self, timeout: Duration) -> io::Result<()> {
        if self.0.read_until(timeout)?.is_none() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.poll()?.ok_or_else(|| invalid("host append has no completion"))
    }
}

fn serve_append(stream: &mut UnixStream) -> io::Result<()> {
    let ReadOffer { request, files: [member, _fence, input], .. } = receive_request::<APPEND_REQUEST_BYTES>(stream, false)?;
    let mut offset = u64::from_le_bytes(request[4..12].try_into().unwrap());
    let mut remaining = u32::from_le_bytes(request[12..].try_into().unwrap()) as usize;
    let meta = member.metadata()?;
    let flags = fcntl_getfl(&member)?;
    if request[..4] != APPEND_MAGIC || !(1..=MAX_APPEND).contains(&remaining)
        || !meta.is_file() || offset.checked_add(remaining as u64).is_none_or(|end| end > meta.len())
        || !flags.intersects(OFlags::WRONLY | OFlags::RDWR)
        || flags.intersects(OFlags::APPEND | OFlags::PATH | OFlags::DIRECT)
        || !fcntl_get_seals(&input)?.contains(immutable_seals()) || input.metadata()?.len() != remaining as u64
    {
        return Err(invalid("host append requires a bounded sealed input and plain file member"));
    }
    let (pipe_in, pipe_out) = pipe_with(PipeFlags::CLOEXEC)?;
    let mut from = 0;
    while remaining > 0 {
        let count = splice(&input, Some(&mut from), &pipe_out, None, remaining, SpliceFlags::empty())?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if splice(&pipe_in, None, &member, Some(&mut offset), count, SpliceFlags::empty())? != count {
            return Err(io::ErrorKind::WriteZero.into());
        }
        remaining -= count;
    }
    // Transfer only. The Pool's original tail check, barrier and stable
    // readback are still required before the new root may be selected.
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn memfd(name: &str) -> File {
        memfd_create(name, MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).unwrap().into()
    }

    #[test]
    fn exact_read_copies_reuse_the_worker_pipe() {
        let source = memfd("source");
        source.write_all_at(&[0x55; 16384], 0).unwrap();
        let mut worker = ReadCopyPipe { idle: None, reuse: true };
        let first = memfd("first");
        worker.copy(&source, &first, [(0, 16384)]).unwrap();
        let inode = File::from(worker.idle.as_ref().unwrap().0.try_clone().unwrap()).metadata().unwrap().ino();
        let second = memfd("second");
        source.write_all_at(&[0xa6; 16384], 0).unwrap();
        worker.copy(&source, &second, [(8192, 4096), (0, 4096)]).unwrap();
        assert_eq!(File::from(worker.idle.as_ref().unwrap().0.try_clone().unwrap()).metadata().unwrap().ino(), inode);
        assert_eq!(second.metadata().unwrap().len(), 8192);
        let mut result = [0; 8192];
        second.read_exact_at(&mut result, 0).unwrap();
        assert_eq!(result, [0xa6; 8192]);
        assert_eq!(fcntl_get_seals(&second).unwrap(), immutable_seals());
    }

    #[test]
    fn failed_output_discards_the_pipe_and_its_undrained_bytes() {
        let source = memfd("source");
        source.write_all_at(&[0x55; 8192], 0).unwrap();
        let mut worker = ReadCopyPipe { idle: None, reuse: true };
        worker.copy(&source, &memfd("warm"), [(0, 4096)]).unwrap();
        let rejected = memfd("sealed");
        fcntl_add_seals(&rejected, immutable_seals()).unwrap();
        assert!(worker.copy(&source, &rejected, [(0, 4096)]).is_err());
        assert!(worker.idle.is_none());
        assert_eq!(rejected.metadata().unwrap().len(), 0);
        source.write_all_at(&[0xa6; 8192], 0).unwrap();
        let next = memfd("next");
        worker.copy(&source, &next, [(0, 8192)]).unwrap();
        let mut result = [0; 8192];
        next.read_exact_at(&mut result, 0).unwrap();
        assert_eq!(result, [0xa6; 8192]);
    }

    fn pending_custody() -> (PendingReadFrames, UnixStream, File) {
        let (client, server) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK).unwrap();
        let output: File = memfd_create("tidefs-test-read-output", MemfdFlags::CLOEXEC).unwrap().into();
        let pending = PendingReadFrames {
            status: HostStatus::new(client),
            output,
            len: 0,
            verification: None,
            custody: Some(ReadCustody { reader: reader.into(), status_lost: false, released: false }),
        };
        (pending, server, writer.into())
    }

    #[test]
    fn status_eof_does_not_release_worker_custody() {
        let (mut pending, status, custody) = pending_custody();
        drop(status);
        assert_eq!(pending.poll_retired().unwrap(), None);
        assert!(!pending.has_terminal_status());
        drop(custody);
        assert_eq!(pending.poll_retired().unwrap(), Some(()));
        assert!(pending.has_terminal_status());
    }

    #[test]
    fn status_completion_cannot_precede_worker_custody() {
        let (mut pending, mut status, custody) = pending_custody();
        status.write_all(&0_i32.to_le_bytes()).unwrap();
        let error = pending.poll().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!pending.has_terminal_status());
        drop(custody);
        assert_eq!(pending.poll_retired().unwrap(), Some(()));
        assert!(pending.has_terminal_status());
    }
}
