// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Host-scoped positioned I/O. Callers retain selection and publication.

use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex};
use std::time::Duration;

use rustix::fs::{memfd_create, MemfdFlags};
use rustix::net::{
    connect, recvmsg, sendmsg, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};

const VERSION: [u8; 4] = *b"TFI4";
const HEADER: usize = 8;
const RANGE: usize = 16;
const MAX_RANGES: usize = 16;
pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
const INLINE_BYTES: usize = 1024;
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
enum Lane {
    Read,
    Write,
}

impl Lane {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn require_root(stream: &UnixStream) -> io::Result<()> {
    if rustix::net::sockopt::socket_peercred(stream)?.uid.as_raw() == 0 {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "expected a root peer"))
    }
}

fn check_directory(meta: &std::fs::Metadata) -> io::Result<()> {
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(invalid("host I/O directory must be private and root-owned"));
    }
    Ok(())
}

fn connect_lane(directory: &Path, lane: Lane, nonblocking: bool) -> io::Result<UnixStream> {
    let mut flags = SocketFlags::CLOEXEC;
    if nonblocking {
        flags |= SocketFlags::NONBLOCK;
    }
    let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
    connect(&fd, &SocketAddrUnix::new(directory.join(lane.name()))?)?;
    Ok(UnixStream::from(fd))
}

fn range_batch_len(ranges: &[(u64, usize)]) -> io::Result<usize> {
    if !(1..=MAX_RANGES).contains(&ranges.len()) {
        return Err(invalid("positioned I/O is outside the range count bound"));
    }
    let mut total = 0;
    for &(offset, len) in ranges {
        if len == 0 || len > MAX_BYTES - total || offset > i64::MAX as u64 - len as u64 {
            return Err(invalid("positioned I/O is outside the request bound"));
        }
        total += len;
    }
    Ok(total)
}

/// The mount owns sockets, not workers. All clients for one node use the
/// same service. Once admitted, a request does not retry I/O on disconnect.
#[derive(Clone, Debug)]
pub struct Client {
    directory: PathBuf,
    fence: Arc<Mutex<Option<File>>>,
    write_uncertain: Arc<AtomicBool>,
}

impl Client {
    /// Discover a configured host service before serving a mounted Pool.
    /// A configured but unavailable service must not select local I/O instead.
    pub fn discover(directory: &Path, fence: impl FnOnce() -> io::Result<File>) -> io::Result<Option<Self>> {
        let meta = match directory.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        check_directory(&meta)?;
        for lane in [Lane::Read, Lane::Write] {
            // No I/O frame or member descriptor is delegated during startup.
            let probe = connect_lane(directory, lane, true)?;
            require_root(&probe)?;
        }
        Ok(Some(Self {
            directory: directory.to_path_buf(), fence: Arc::new(Mutex::new(Some(fence()?))),
            write_uncertain: Arc::new(AtomicBool::new(false)),
        }))
    }

    fn start(
        &self, lane: Lane, descriptors: &[std::os::fd::BorrowedFd<'_>], ranges: &[(u64, usize)],
    ) -> io::Result<UnixStream> {
        range_batch_len(ranges)?;
        let mut frame = [0; HEADER + RANGE * MAX_RANGES];
        frame[..4].copy_from_slice(&VERSION);
        frame[4..8].copy_from_slice(&(ranges.len() as u32).to_le_bytes());
        for (row, &(offset, len)) in frame[HEADER..].chunks_exact_mut(RANGE).zip(ranges) {
            row[..8].copy_from_slice(&offset.to_le_bytes());
            row[8..].copy_from_slice(&(len as u64).to_le_bytes());
        }
        let frame = &frame[..HEADER + RANGE * ranges.len()];
        // Blocking submission provides backpressure, not a local fallback or
        // EIO at a full accept queue. A deferred worker never waits for a drain.
        let mut stream = connect_lane(&self.directory, lane, false)?;
        require_root(&stream)?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(descriptors)) {
            return Err(invalid("could not carry the positioned I/O descriptors"));
        }
        let sent = sendmsg(&stream, &[IoSlice::new(frame)], &mut ancillary, SendFlags::NOSIGNAL)?;
        if sent == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        stream.write_all(&frame[sent..])?;
        Ok(stream)
    }

    pub(crate) fn begin_read(&self, file: &File, ranges: &[(u64, usize)]) -> io::Result<PendingRead> {
        let len = range_batch_len(ranges)?;
        let output = read_output()?;
        let stream = self.start(Lane::Read, &[file.as_fd(), output.as_fd()], ranges)?;
        stream.set_nonblocking(true)?;
        Ok(PendingRead { stream, output, len, status: [0; 4], header_read: 0 })
    }

    pub fn read_exact_at(&self, file: &File, out: &mut [u8], offset: u64) -> io::Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        if out.len() <= INLINE_BYTES {
            let mut stream = self.start(Lane::Read, &[file.as_fd()], &[(offset, out.len())])?;
            status(&mut stream)?;
            return stream.read_exact(out);
        }
        let output = read_output()?;
        for (index, chunk) in out.chunks_mut(MAX_BYTES).enumerate() {
            let start = offset.checked_add((index * MAX_BYTES) as u64)
                .ok_or_else(|| invalid("positioned read offset overflow"))?;
            let mut stream = self.start(Lane::Read, &[file.as_fd(), output.as_fd()], &[(start, chunk.len())])?;
            status(&mut stream)?;
            output.read_exact_at(chunk, 0)?;
        }
        Ok(())
    }

    pub(crate) fn write_uncertain(&self) -> bool {
        self.write_uncertain.load(Ordering::Acquire)
    }

    fn write_allowed(&self) -> io::Result<()> {
        if self.write_uncertain() {
            return Err(io::Error::other("delegated member write requires reopening the Pool"));
        }
        Ok(())
    }

    /// Stop new write admission after the mounted carrier drains. Workers
    /// keep their exact received import lock through terminal I/O.
    pub fn close_write_admission(&self) {
        self.fence.lock().unwrap().take();
    }

    fn start_write(
        &self, file: &File, input: Option<&File>, offset: u64, len: usize,
    ) -> io::Result<PendingWrite> {
        self.write_allowed()?;
        let fence = self.fence.lock().unwrap().as_ref()
            .ok_or_else(|| io::Error::other("host write admission is closed"))?.try_clone()?;
        let descriptors = [file.as_fd(), fence.as_fd(), input.unwrap_or(file).as_fd()];
        // A transport failure may happen after a worker received all of the
        // frame or while its syscall is still running. Fence the entire Pool,
        // not just this descriptor. Only reopen plus the OFD fence can retry.
        let stream = self.start(Lane::Write, &descriptors[..2 + usize::from(input.is_some())],
            &[(offset, len)]).inspect_err(|_| self.write_uncertain.store(true, Ordering::Release))?;
        Ok(PendingWrite { stream, write_uncertain: Arc::clone(&self.write_uncertain), joined: false })
    }

    pub(crate) fn begin_write(&self, file: &File, offset: u64, bytes: &[u8]) -> io::Result<PendingWrite> {
        self.write_allowed()?;
        let input = File::from(memfd_create("tidefs-write-input", MemfdFlags::CLOEXEC)?);
        input.write_all_at(bytes, 0)?;
        self.start_write(file, Some(&input), offset, bytes.len())
    }

    /// `fence` is an open description with a Pool import lock held, not a
    /// pathname. SCM_RIGHTS retains the lock beyond the submitting PID.
    pub(crate) fn write_all_at(&self, file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
        for (index, chunk) in bytes.chunks(MAX_BYTES).enumerate() {
            let start = offset.checked_add((index * MAX_BYTES) as u64)
                .ok_or_else(|| invalid("positioned write offset overflow"))?;
            let mut pending = self.start_write(file, None, start, chunk.len())?;
            pending.stream.write_all(chunk)?;
            pending.wait()?;
        }
        Ok(())
    }
}

#[must_use = "a submitted member write must be joined before retiring its batch"]
pub(crate) struct PendingWrite {
    stream: UnixStream,
    write_uncertain: Arc<AtomicBool>,
    joined: bool,
}

impl PendingWrite {
    pub(crate) fn wait(mut self) -> io::Result<()> {
        status(&mut self.stream)?;
        self.joined = true;
        Ok(())
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        if !self.joined {
            // Even a reported write error may have installed a partial prefix.
            self.write_uncertain.store(true, Ordering::Release);
        }
    }
}

// A worker must not wait for the mount to drain a data socket. Ingress
// can itself be waiting for a later member lookup on this same read lane.
fn read_output() -> io::Result<File> {
    Ok(memfd_create("tidefs-read-output", MemfdFlags::CLOEXEC)?.into())
}

pub(crate) struct PendingRead {
    stream: UnixStream,
    output: File,
    len: usize,
    status: [u8; 4],
    header_read: usize,
}

impl PendingRead {
    pub(crate) fn fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.stream)
    }

    pub(crate) fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        while self.header_read < self.status.len() {
            match self.stream.read(&mut self.status[self.header_read..]) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(n) => self.header_read += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        decode_status(self.status)?;
        let mut bytes = vec![0; self.len];
        self.output.read_exact_at(&mut bytes, 0)?;
        Ok(Some(bytes))
    }
}

fn status(stream: &mut UnixStream) -> io::Result<()> {
    let mut raw = [0; 4];
    stream.read_exact(&mut raw)?;
    decode_status(raw)
}

fn decode_status(raw: [u8; 4]) -> io::Result<()> {
    match i32::from_le_bytes(raw) {
        0 => Ok(()),
        errno if errno > 0 => Err(io::Error::from_raw_os_error(errno)),
        _ => Err(invalid("invalid host I/O completion")),
    }
}

fn execute(stream: &mut UnixStream, lane: Lane, bytes: &mut Vec<u8>) -> io::Result<usize> {
    let mut header = [0; HEADER];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let rx = recvmsg(
        &*stream, &mut [IoSliceMut::new(&mut header)], &mut ancillary, RecvFlags::CMSG_CLOEXEC,
    )?;
    let mut files = Vec::new();
    for message in ancillary.drain() {
        if let RecvAncillaryMessage::ScmRights(fds) = message {
            files.extend(fds.map(File::from));
        }
    }
    if rx.bytes == 0 || rx.flags.intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC) {
        return Err(invalid("missing or truncated positioned I/O request"));
    }
    if !(1..=3).contains(&files.len()) {
        return Err(invalid("incorrect positioned I/O descriptor count"));
    }
    let member = files[0].metadata()?.file_type();
    if !member.is_file() && !member.is_block_device() {
        return Err(invalid("positioned I/O requires a file or block device"));
    }
    stream.read_exact(&mut header[rx.bytes..])?;
    let count = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    if header[..4] != VERSION || !(1..=MAX_RANGES).contains(&count) {
        return Err(invalid("unsupported positioned I/O request"));
    }
    let mut geometry = [0_u8; RANGE * MAX_RANGES];
    stream.read_exact(&mut geometry[..RANGE * count])?;
    let mut ranges = [(0, 0); MAX_RANGES];
    let ranges = &mut ranges[..count];
    for (out, wire) in ranges.iter_mut().zip(geometry.chunks_exact(RANGE)) {
        let len = u64::from_le_bytes(wire[8..].try_into().unwrap());
        *out = (u64::from_le_bytes(wire[..8].try_into().unwrap()),
            usize::try_from(len).map_err(|_| invalid("positioned I/O length overflow"))?);
    }
    let total = range_batch_len(ranges)?;
    match (lane, files.as_slice()) {
        (Lane::Read, [file, output]) => {
            let mut at = 0;
            for &(offset, len) in ranges.iter() {
                bytes.resize(len, 0);
                file.read_exact_at(bytes, offset)?;
                output.write_all_at(bytes, at)?;
                at += len as u64;
            }
            Ok(0)
        }
        (Lane::Read, [file]) if count == 1 && total <= INLINE_BYTES => {
            // Exactly one fresh 1 KiB response fits in the socket even if
            // ingress has not taken its next scheduling turn.
            bytes.resize(total, 0);
            file.read_exact_at(bytes, ranges[0].0)?;
            Ok(total)
        }
        (Lane::Write, [file, _fence, input]) if count == 1 => {
            bytes.resize(total, 0);
            input.read_exact_at(bytes, 0)?;
            file.write_all_at(bytes, ranges[0].0)?;
            Ok(0)
        }
        // This open description is held until the data syscall returns.
        (Lane::Write, [file, _fence]) if count == 1 => {
            bytes.resize(total, 0);
            stream.read_exact(bytes)?;
            file.write_all_at(bytes, ranges[0].0)?;
            Ok(0)
        }
        _ => Err(invalid("positioned I/O does not match its lane")),
    }
}

fn serve(listener: &UnixListener, lane: Lane) -> io::Result<()> {
    let mut bytes = Vec::new();
    loop {
        let (mut stream, _) = match listener.accept() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if require_root(&stream).is_err()
            || stream.set_read_timeout(Some(FRAME_TIMEOUT)).is_err()
            || stream.set_write_timeout(Some(FRAME_TIMEOUT)).is_err()
        {
            continue;
        }
        match execute(&mut stream, lane, &mut bytes) {
            Ok(length) => {
                let _ = stream.write_all(&0_i32.to_le_bytes())
                    .and_then(|()| stream.write_all(&bytes[..length]));
            }
            Err(error) => {
                let errno = error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error());
                let _ = stream.write_all(&errno.to_le_bytes());
            }
        }
    }
}

/// The listeners are shared; a waiting connection belongs to neither a
/// mount nor a worker. Each worker accepts and completes one bounded job.
pub fn run(directory: &Path, read_workers: usize, write_workers: usize) -> io::Result<()> {
    if rustix::process::geteuid().as_raw() != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "host I/O requires root"));
    }
    check_directory(&directory.symlink_metadata()?)?;
    if !(1..=16).contains(&read_workers) || !(1..=16).contains(&write_workers) {
        return Err(invalid("host I/O worker limits must be 1..=16"));
    }
    let read = UnixListener::bind(directory.join(Lane::Read.name()))?;
    let write = UnixListener::bind(directory.join(Lane::Write.name()))?;
    for lane in [Lane::Read, Lane::Write] {
        std::fs::set_permissions(directory.join(lane.name()), std::fs::Permissions::from_mode(0o600))?;
    }
    let mut workers = Vec::new();
    for (lane, listener, width) in [(Lane::Read, read, read_workers), (Lane::Write, write, write_workers)] {
        for id in 0..width {
            let listener = listener.try_clone()?;
            workers.push(std::thread::Builder::new().name(format!("tidefs-{}-{id}", lane.name()))
                .spawn(move || serve(&listener, lane))?);
        }
    }
    for worker in workers {
        worker.join().map_err(|_| io::Error::other("host I/O worker panicked"))??;
    }
    Ok(())
}
