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
const STABLE_WRITE: u32 = 1 << 31;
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

struct RequestFrame {
    bytes: [u8; HEADER + RANGE * MAX_RANGES],
    len: usize,
}

impl RequestFrame {
    fn new(ranges: &[(u64, usize)]) -> Self {
        let mut bytes = [0; HEADER + RANGE * MAX_RANGES];
        bytes[..4].copy_from_slice(&VERSION);
        bytes[4..8].copy_from_slice(&(ranges.len() as u32).to_le_bytes());
        for (row, &(offset, len)) in bytes[HEADER..].chunks_exact_mut(RANGE).zip(ranges) {
            row[..8].copy_from_slice(&offset.to_le_bytes());
            row[8..].copy_from_slice(&(len as u64).to_le_bytes());
        }
        Self { bytes, len: HEADER + RANGE * ranges.len() }
    }

    fn send(&self, stream: &UnixStream, fds: &[std::os::fd::BorrowedFd<'_>]) -> io::Result<usize> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(invalid("could not carry the positioned I/O descriptors"));
        }
        let sent = sendmsg(stream, &[IoSlice::new(&self.bytes[..self.len])], &mut ancillary,
            SendFlags::NOSIGNAL)?;
        if sent == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        Ok(sent)
    }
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
        let frame = RequestFrame::new(ranges);
        let mut stream = connect_lane(&self.directory, lane, false)?;
        require_root(&stream)?;
        let sent = frame.send(&stream, descriptors)?;
        stream.write_all(&frame.bytes[sent..frame.len])?;
        Ok(stream)
    }

    pub(crate) fn begin_read(&self, file: &File, ranges: &[(u64, usize)]) -> io::Result<PendingRead> {
        let len = range_batch_len(ranges)?;
        let output = read_output()?;
        let frame = RequestFrame::new(ranges);
        let handoff = match try_submit_read(&self.directory, file, &output, &frame)? {
            Some(stream) => ReadHandoff::Submitted(stream),
            None => ReadHandoff::Parked {
                directory: self.directory.clone(),
                file: file.try_clone()?,
                frame,
                retry: RetryClock::new()?,
            },
        };
        Ok(PendingRead { handoff, output, len, completion: StatusRead::default() })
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

    fn import_fence(&self) -> io::Result<File> {
        self.fence.lock().unwrap().as_ref()
            .ok_or_else(|| io::Error::other("host write admission is closed"))?.try_clone()
    }

    fn fence_uncertain(&self) {
        self.write_uncertain.store(true, Ordering::Release);
    }

    fn try_submit_write(&self, file: &File, input: &File, frame: &RequestFrame)
        -> io::Result<Option<UnixStream>>
    {
        self.write_allowed()?;
        let fence = self.import_fence()?;
        try_submit(&self.directory, Lane::Write, &[file.as_fd(), fence.as_fd(), input.as_fd()],
            frame, || self.fence_uncertain())
    }

    pub(crate) fn begin_write(&self, file: &File, offset: u64, bytes: &[u8]) -> io::Result<PendingWrite> {
        self.begin_positioned_write(file, offset, bytes, false)
    }

    pub(crate) fn begin_stable_write(&self, file: &File, offset: u64, bytes: &[u8]) -> io::Result<PendingWrite> {
        self.begin_positioned_write(file, offset, bytes, true)
    }

    fn begin_positioned_write(&self, file: &File, offset: u64, bytes: &[u8], stable: bool) -> io::Result<PendingWrite> {
        self.write_allowed()?;
        let ranges = [(offset, bytes.len())];
        range_batch_len(&ranges)?;
        // Preparation of the input is separate from the nonblocking post.
        let input = File::from(memfd_create("tidefs-write-input", MemfdFlags::CLOEXEC)?);
        input.write_all_at(bytes, 0)?;
        let mut frame = RequestFrame::new(&ranges);
        if stable {
            frame.bytes[4..8].copy_from_slice(&(1 | STABLE_WRITE).to_le_bytes());
        }
        let handoff = match self.try_submit_write(file, &input, &frame)? {
            Some(stream) => WriteHandoff::Posted(stream),
            None => WriteHandoff::Parked { file: file.try_clone()?, input, frame, retry: RetryClock::new()? },
        };
        Ok(PendingWrite { client: self.clone(), handoff, completion: StatusRead::default() })
    }

    /// The synchronous carrier also holds the exact import description until
    /// terminal I/O. It does not retry failed or uncertain writes.
    pub(crate) fn write_all_at(&self, file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
        for (index, chunk) in bytes.chunks(MAX_BYTES).enumerate() {
            let start = offset.checked_add((index * MAX_BYTES) as u64)
                .ok_or_else(|| invalid("positioned write offset overflow"))?;
            self.begin_write(file, start, chunk)?.wait()?;
        }
        Ok(())
    }
}

enum WriteHandoff {
    Parked { file: File, input: File, frame: RequestFrame, retry: RetryClock },
    Posted(UnixStream),
    Complete,
    Uncertain,
}

#[must_use = "a posted member write must finish before publication"]
pub(crate) struct PendingWrite {
    client: Client,
    handoff: WriteHandoff,
    completion: StatusRead,
}

impl PendingWrite {
    pub(crate) fn readiness(&self, out: &mut Vec<i32>) {
        use std::os::fd::AsRawFd;
        match &self.handoff {
            WriteHandoff::Parked { retry, .. } => out.push(retry.0.as_raw_fd()),
            WriteHandoff::Posted(stream) => out.push(stream.as_raw_fd()),
            WriteHandoff::Complete | WriteHandoff::Uncertain => {}
        }
    }

    pub(crate) fn poll(&mut self) -> io::Result<bool> {
        let stream = match &mut self.handoff {
            WriteHandoff::Parked { file, input, frame, retry } => {
                if !retry.expired()? {
                    return Ok(false);
                }
                match self.client.try_submit_write(file, input, frame)? {
                    Some(stream) => {
                        self.handoff = WriteHandoff::Posted(stream);
                        return self.poll();
                    }
                    None => {
                        retry.arm()?;
                        return Ok(false);
                    }
                }
            }
            WriteHandoff::Posted(stream) => stream,
            WriteHandoff::Complete => return Ok(true),
            WriteHandoff::Uncertain => return Err(rustix::io::Errno::IO.into()),
        };
        match self.completion.poll(stream) {
            Ok(false) => Ok(false),
            Ok(true) => {
                self.handoff = WriteHandoff::Complete;
                Ok(true)
            }
            Err(error) => {
                self.client.fence_uncertain();
                self.handoff = WriteHandoff::Uncertain;
                Err(error)
            }
        }
    }

    // Only the existing synchronous caller waits here. A detached caller
    // polls the same state and returns to dispatch on Pending.
    pub(crate) fn wait(mut self) -> io::Result<()> {
        use rustix::event::{poll, PollFd, PollFlags};
        while !self.poll()? {
            let fd = match &self.handoff {
                WriteHandoff::Parked { retry, .. } => retry.0.as_fd(),
                WriteHandoff::Posted(stream) => stream.as_fd(),
                WriteHandoff::Complete | WriteHandoff::Uncertain => unreachable!(),
            };
            match poll(&mut [PollFd::from_borrowed_fd(fd, PollFlags::IN)], None) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        if matches!(&self.handoff, WriteHandoff::Posted(_)) {
            // Errors may leave a partial write on media. Parked attempts
            // have not sent a frame and do not by themselves fence mutation.
            self.client.fence_uncertain();
        }
    }
}

// A worker must not wait for the mount to drain a data socket. Ingress
// can itself be waiting for a later member lookup on this same read lane.
fn read_output() -> io::Result<File> {
    Ok(memfd_create("tidefs-read-output", MemfdFlags::CLOEXEC)?.into())
}

// A full AF_UNIX accept queue returns EAGAIN without a connected socket.
// A timer is needed only for a parked submission, not for successful posts.
// Do not treat lack of an accept slot as a media error or retry a partial post.
fn try_submit_read(directory: &Path, file: &File, output: &File, frame: &RequestFrame)
    -> io::Result<Option<UnixStream>>
{
    try_submit(directory, Lane::Read, &[file.as_fd(), output.as_fd()], frame, || {})
}

fn try_submit(directory: &Path, lane: Lane, fds: &[std::os::fd::BorrowedFd<'_>],
    frame: &RequestFrame, partial: impl FnOnce()) -> io::Result<Option<UnixStream>>
{
    let stream = match connect_lane(directory, lane, true) {
        Ok(stream) => stream,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(error) => return Err(error),
    };
    require_root(&stream)?;
    match frame.send(&stream, fds) {
        Ok(n) if n == frame.len => Ok(Some(stream)),
        Ok(_) => {
            partial();
            Err(invalid("partial host I/O submission"))
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    }
}

struct RetryClock(File);

impl RetryClock {
    fn new() -> io::Result<Self> {
        use rustix::time::{timerfd_create, TimerfdClockId, TimerfdFlags};
        let clock = Self(timerfd_create(TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK)?.into());
        clock.arm()?;
        Ok(clock)
    }

    fn arm(&self) -> io::Result<()> {
        use rustix::time::{timerfd_settime, Itimerspec, TimerfdTimerFlags, Timespec};
        timerfd_settime(&self.0, TimerfdTimerFlags::empty(), &Itimerspec {
            it_interval: Timespec { tv_sec: 0, tv_nsec: 0 },
            it_value: Timespec { tv_sec: 0, tv_nsec: 5_000_000 },
        })?;
        Ok(())
    }

    fn expired(&mut self) -> io::Result<bool> {
        loop {
            match self.0.read(&mut [0; 8]) {
                Ok(8) => return Ok(true),
                Ok(_) => return Err(invalid("short host-lane retry notification")),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

enum ReadHandoff {
    Parked { directory: PathBuf, file: File, frame: RequestFrame, retry: RetryClock },
    Submitted(UnixStream),
}

pub(crate) struct PendingRead {
    handoff: ReadHandoff,
    output: File,
    len: usize,
    completion: StatusRead,
}

impl PendingRead {
    pub(crate) fn fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        match &self.handoff {
            ReadHandoff::Parked { retry, .. } => retry.0.as_raw_fd(),
            ReadHandoff::Submitted(stream) => stream.as_raw_fd(),
        }
    }

    pub(crate) fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        let stream = match &mut self.handoff {
            ReadHandoff::Parked { directory, file, frame, retry } => {
                if !retry.expired()? {
                    return Ok(None);
                }
                match try_submit_read(directory, file, &self.output, frame)? {
                    Some(stream) => {
                        self.handoff = ReadHandoff::Submitted(stream);
                        return self.poll();
                    }
                    None => {
                        retry.arm()?;
                        return Ok(None);
                    }
                }
            }
            ReadHandoff::Submitted(stream) => stream,
        };
        if !self.completion.poll(stream)? {
            return Ok(None);
        }
        let mut bytes = vec![0; self.len];
        self.output.read_exact_at(&mut bytes, 0)?;
        Ok(Some(bytes))
    }
}

#[derive(Default)]
struct StatusRead {
    status: [u8; 4],
    read: usize,
}

impl StatusRead {
    fn poll(&mut self, stream: &mut UnixStream) -> io::Result<bool> {
        while self.read < self.status.len() {
            match stream.read(&mut self.status[self.read..]) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(n) => self.read += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        decode_status(self.status)?;
        Ok(true)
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
    let control = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let stable = control & STABLE_WRITE != 0;
    let count = (control & !STABLE_WRITE) as usize;
    if header[..4] != VERSION || !(1..=MAX_RANGES).contains(&count)
        || (stable && !matches!(lane, Lane::Write))
    {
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
        // The import description stays held until this syscall is terminal.
        (Lane::Write, [file, _fence, input]) if count == 1 => {
            bytes.resize(total, 0);
            input.read_exact_at(bytes, 0)?;
            let offset = ranges[0].0;
            file.write_all_at(bytes, offset)?;
            if stable {
                file.sync_data()?;
                // Read bounded pieces of the exact frame after the barrier.
                // The input stays independent of the member and provider result.
                let mut observed = [0; 16 * 1024];
                let mut at = offset;
                for expected in bytes.chunks(observed.len()) {
                    let observed = &mut observed[..expected.len()];
                    file.read_exact_at(observed, at)?;
                    if observed != expected {
                        return Err(invalid("stable write readback differs"));
                    }
                    at += expected.len() as u64;
                }
            }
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
