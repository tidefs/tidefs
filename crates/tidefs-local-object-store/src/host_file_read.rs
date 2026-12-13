// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded host foreground workers. Members and import claims are lent, never
//! opened by path in the worker. The caller retains all selection authority.

use std::fs::{File, Permissions};
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use rustix::fs::{fcntl_add_seals, fcntl_get_seals, fcntl_getfl, memfd_create, MemfdFlags, OFlags, SealFlags};
use rustix::net::{connect, recvmsg, sendmsg, socket_with, AddressFamily, RecvAncillaryBuffer,
    RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage,
    SendFlags, SocketAddrUnix, SocketFlags, SocketType};
use rustix::pipe::{pipe_with, splice, PipeFlags, SpliceFlags};

const MANIFEST_MAGIC: [u8; 4] = *b"TMR1";
const FILE_MAGIC: [u8; 4] = *b"TFR1";
const READ_LANE: &str = "file-read";
const WRITE_LANE: &str = "append-write";
const PREPARE_MAGIC: [u8; 4] = *b"TPW1";
const APPEND_MAGIC: [u8; 4] = *b"TAW2";
const APPEND_REQUEST_BYTES: usize = 16;
pub(crate) const MAX_APPEND: usize = 512 * 1024;
const MAX_SMALL_FRAME: usize = 9 * 1024;
const MAX_FILE_FRAME: usize = 132 * 1024;
const REQUEST_BYTES: usize = 4 + 2 * 12;
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);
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
}

impl FrameReadKind {
    fn magic(self) -> [u8; 4] {
        match self { Self::Manifest => MANIFEST_MAGIC, Self::File => FILE_MAGIC }
    }

    fn checked_len(self, ranges: [(u64, usize); 2]) -> io::Result<usize> {
        // Both requests start with a small receipt. Only File allows a
        // full data frame as the second range. Total output stays bounded.
        let payload_max = match self { Self::Manifest => MAX_SMALL_FRAME, Self::File => MAX_FILE_FRAME };
        for ((offset, len), max) in ranges.into_iter().zip([MAX_SMALL_FRAME, payload_max]) {
            if !(1..=max).contains(&len) || offset > i64::MAX as u64 - len as u64 {
                return Err(invalid("host read range outside the admitted bound"));
            }
        }
        Ok(ranges[0].1 + ranges[1].1)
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
}

/// One submitted read. The socket becomes readable only after the worker
/// drops its member, import lock and output descriptors. The import lock
/// protects takeover even if the submitting owner exits without polling.
pub(crate) struct PendingReadFrames {
    status: HostStatus,
    output: File,
    len: usize,
}

impl PendingReadFrames {
    /// Register this descriptor until the reply or EOF has been consumed.
    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.status.stream.as_fd()
    }

    /// An exact status arrives only after all worker descriptors drop.
    pub(crate) fn has_terminal_status(&self) -> bool {
        self.status.received == self.status.bytes.len()
    }

    /// Receive both exact frames, with no retry on media when custody was lent.
    pub fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.status.poll()?.is_none() {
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
    let stream = connect_lane(directory, READ_LANE)?;
    let output: File = memfd_create("tidefs-read-output", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();
    let mut request = [0; REQUEST_BYTES];
    request[..4].copy_from_slice(&kind.magic());
    for (row, (offset, len)) in request[4..].chunks_exact_mut(12).zip(ranges) {
        row[..8].copy_from_slice(&offset.to_le_bytes());
        row[8..].copy_from_slice(&(len as u32).to_le_bytes());
    }
    // A positive short send may already have handed off the descriptors.
    // Let the server observe the incomplete request and retire its custody.
    if send_request(&stream, &request, [member.as_fd(), import_fence.as_fd(), output.as_fd()])? != request.len() {
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }
    Ok(PendingReadFrames { status: HostStatus::new(stream), output, len })
}

fn copy_frames(member: &File, output: &File, ranges: [(u64, usize); 2]) -> io::Result<()> {
    let (pipe_in, pipe_out) = pipe_with(PipeFlags::CLOEXEC)?;
    let mut dest = 0;
    for (mut offset, mut left) in ranges {
        while left > 0 {
            let count = splice(member, Some(&mut offset), &pipe_out, None, left, SpliceFlags::empty())?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let mut pipe_bytes = count;
            while pipe_bytes > 0 {
                let written = splice(&pipe_in, None, output, Some(&mut dest), pipe_bytes, SpliceFlags::empty())?;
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

fn receive_request<const SIZE: usize>(stream: &mut UnixStream) -> io::Result<([u8; SIZE], Option<[File; 3]>)> {
    let mut request = [0; SIZE];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let rx = recvmsg(&*stream, &mut [IoSliceMut::new(&mut request)], &mut ancillary, RecvFlags::CMSG_CLOEXEC)?;
    let mut files = ancillary.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(files) => Some(files),
        _ => None,
    }).flatten().map(File::from);
    let rights = if let Some(first) = files.next() {
        let mut next = || files.next().ok_or_else(|| invalid("missing host I/O descriptor"));
        Some([first, next()?, next()?])
    } else {
        None
    };
    if files.next().is_some() || rx.bytes == 0 || rx.flags.intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC) {
        return Err(invalid("truncated host I/O request"));
    }
    stream.read_exact(&mut request[rx.bytes..])?;
    Ok((request, rights))
}

fn serve_request(stream: &mut UnixStream) -> io::Result<()> {
    let (request, rights) = receive_request::<REQUEST_BYTES>(stream)?;
    let [member, _fence, output] = rights.ok_or_else(|| invalid("missing host read descriptors"))?;
    let kind = match request[..4].try_into().unwrap() {
        MANIFEST_MAGIC => FrameReadKind::Manifest,
        FILE_MAGIC => FrameReadKind::File,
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
    copy_frames(&member, &output, ranges)
}

/// Serve a single host endpoint, shared by every Pool process that connects.
/// The kernel backlog and this fixed worker count bound unconsumed requests.
pub fn run(directory: &Path, workers: usize) -> io::Result<()> {
    run_lane(directory, READ_LANE, workers, |stream| {
        serve_request(stream)?;
        Ok(None)
    })
}

/// Run a separate WRITE service for exact reserved member prefixes.
pub fn run_write(directory: &Path, workers: usize) -> io::Result<()> {
    run_lane(directory, WRITE_LANE, workers, serve_write)
}

/// One submitted prefix. A complete success status follows the member
/// barrier and retirement of the service's descriptors.
pub(crate) struct PendingAppend(HostStatus);

impl PendingAppend {
    pub(crate) fn readiness(&self) -> BorrowedFd<'_> { self.0.stream.as_fd() }
    pub(crate) fn poll(&mut self) -> io::Result<bool> { self.0.poll().map(|status| status.is_some()) }
}

pub(crate) fn post_append(directory: &Path, member: &File, fence: &File, offset: u64, bytes: &[u8])
    -> io::Result<Option<PendingAppend>>
{
    if !(1..=MAX_APPEND).contains(&bytes.len()) || offset.checked_add(bytes.len() as u64).is_none() {
        return Err(invalid("invalid host append bounds"));
    }
    let stream = match connect_lane(directory, WRITE_LANE) {
        Ok(stream) => stream,
        Err(_) => return Ok(None), // no descriptor left the owner
    };
    let input: File = memfd_create("tidefs-close-input", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();
    input.write_all_at(bytes, 0)?;
    fcntl_add_seals(&input, immutable_seals())?;
    let mut request = [0; APPEND_REQUEST_BYTES];
    request[..4].copy_from_slice(&APPEND_MAGIC);
    request[4..12].copy_from_slice(&offset.to_le_bytes());
    request[12..].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    if send_request(&stream, &request, [member.as_fd(), fence.as_fd(), input.as_fd()])? != request.len() {
        return Err(invalid("partial host append request"));
    }
    Ok(Some(PendingAppend(HostStatus::new(stream))))
}

fn run_lane(directory: &Path, lane: &str, workers: usize,
            serve: fn(&mut UnixStream) -> io::Result<Option<[u8; PLAIN_FACTS_BYTES]>>) -> io::Result<()> {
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
                    let (status, facts) = match serve(&mut stream) {
                        Ok(facts) => (0, facts),
                        Err(error) => (error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error()), None),
                    };
                    if stream.write_all(&status.to_le_bytes()).is_ok() {
                        if let Some(facts) = facts { let _ = stream.write_all(&facts); }
                    }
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

fn send_request(stream: &UnixStream, request: &[u8], files: [BorrowedFd<'_>; 3]) -> io::Result<usize> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if !ancillary.push(SendAncillaryMessage::ScmRights(&files)) {
        return Err(invalid("host I/O descriptors do not fit"));
    }
    Ok(sendmsg(stream, &[IoSlice::new(request)], &mut ancillary, SendFlags::NOSIGNAL)?)
}

/// Maximum payload per one-shot plain preparation request.
pub const PLAIN_WRITE_MAX: usize = 128 * 1024;
const PLAIN_FACTS_BYTES: usize = 33;

/// Data-only preparation from the trusted local WRITE service. This does not
/// have an inode, receipt, member, or Pool generation.
#[derive(Clone, Copy)]
pub struct PlainWriteFacts {
    /// Whether a new file needs a physical leaf for these bytes.
    pub nonzero: bool,
    /// BLAKE3 of the exact request bytes, for its finalized extent.
    pub checksum: [u8; 32],
}

/// Pending identity-free preparation; the caller retains the original bytes.
pub struct PendingPlainWrite {
    status: HostStatus,
    facts: [u8; PLAIN_FACTS_BYTES],
    received: usize,
}

impl PendingPlainWrite {
    /// Reply readiness, not media durability.
    pub fn readiness(&self) -> BorrowedFd<'_> { self.status.stream.as_fd() }

    /// Consume an exact result without waiting on the socket.
    pub fn poll(&mut self) -> io::Result<Option<PlainWriteFacts>> {
        if self.status.poll()?.is_none() { return Ok(None); }
        while self.received < self.facts.len() {
            match self.status.stream.read(&mut self.facts[self.received..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => self.received += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        if self.facts[0] > 1 { return Err(invalid("unknown prepared plain write flags")); }
        Ok(Some(PlainWriteFacts { nonzero: self.facts[0] != 0, checksum: self.facts[1..].try_into().unwrap() }))
    }
}

/// Send only bytes to the same worker pool that handles member writes. The
/// nonblocking send must copy the complete bounded request or it is discarded.
pub fn post_plain_write(directory: &Path, bytes: &[u8]) -> io::Result<PendingPlainWrite> {
    if !(1..=PLAIN_WRITE_MAX).contains(&bytes.len()) { return Err(invalid("invalid plain preparation bounds")); }
    let stream = connect_lane(directory, WRITE_LANE)?;
    let mut header = [0; APPEND_REQUEST_BYTES];
    header[..4].copy_from_slice(&PREPARE_MAGIC);
    header[12..].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    let mut no_rights = SendAncillaryBuffer::default();
    let len = sendmsg(&stream, &[IoSlice::new(&header), IoSlice::new(bytes)], &mut no_rights, SendFlags::NOSIGNAL)?;
    if len != header.len() + bytes.len() { return Err(invalid("partial host prepare request")); }
    Ok(PendingPlainWrite { status: HostStatus::new(stream), facts: [0; PLAIN_FACTS_BYTES], received: 0 })
}

fn serve_write(stream: &mut UnixStream) -> io::Result<Option<[u8; PLAIN_FACTS_BYTES]>> {
    let (request, rights) = receive_request::<APPEND_REQUEST_BYTES>(stream)?;
    match (request[..4].try_into().unwrap(), rights) {
        (APPEND_MAGIC, Some(files)) => {
            serve_append(request, files)?;
            Ok(None)
        }
        (PREPARE_MAGIC, None) => {
            let len = u32::from_le_bytes(request[12..].try_into().unwrap()) as usize;
            if !(1..=PLAIN_WRITE_MAX).contains(&len) || request[4..12] != [0; 8] {
                return Err(invalid("invalid plain prepare request"));
            }
            let mut input = vec![0; len];
            stream.read_exact(&mut input)?;
            let mut facts = [0; PLAIN_FACTS_BYTES];
            facts[0] = u8::from(input.iter().any(|byte| *byte != 0));
            facts[1..].copy_from_slice(blake3::hash(&input).as_bytes());
            Ok(Some(facts))
        }
        _ => Err(invalid("unknown host write request or descriptor rights")),
    }
}

fn serve_append(request: [u8; APPEND_REQUEST_BYTES], [member, _fence, input]: [File; 3]) -> io::Result<()> {
    let mut offset = u64::from_le_bytes(request[4..12].try_into().unwrap());
    let mut remaining = u32::from_le_bytes(request[12..].try_into().unwrap()) as usize;
    let meta = member.metadata()?;
    let flags = fcntl_getfl(&member)?;
    if !(1..=MAX_APPEND).contains(&remaining)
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
    // This is the close dependency barrier. Only the owner can verify
    // and install the prefix or select a root.
    member.sync_data()
}
