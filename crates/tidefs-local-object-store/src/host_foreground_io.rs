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

use rustix::fs::{fcntl_add_seals, fcntl_get_seals, flock, memfd_create, open, openat, FlockOperation, MemfdFlags, Mode, OFlags, SealFlags};
use rustix::net::{
    connect, recvmsg, sendmsg, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};

const VERSION: [u8; 4] = *b"TFI4";
const HEADER: usize = 8;
const STABLE_WRITE: u32 = 1 << 31;
const BODY_CREDIT: u32 = 1 << 30;
const SELECTOR_PAIR: u32 = 1 << 29;
const MEMBER_SYNC: u32 = 1 << 28;
const RANGE: usize = 16;
const MAX_RANGES: usize = 16;
pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
const INLINE_BYTES: usize = 1024;
const MEDIA_SCRATCH: usize = 512 * 1024;
const VERIFY_SCRATCH: usize = 16 * 1024;
const FRAME_META: usize = 8 + 32;
const WITNESS_BYTES: usize = 8 + 32 * 3;
const MAX_FRAME_INPUT: usize = 256 * 1024 + 44;
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
enum Lane {
    Read,
    Write,
    Frame,
}

impl Lane {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Frame => "frame",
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

    fn set_body_credit(&mut self) {
        let control = u32::from_le_bytes(self.bytes[4..8].try_into().unwrap()) | BODY_CREDIT;
        self.bytes[4..8].copy_from_slice(&control.to_le_bytes());
    }

    fn send(&self, stream: &UnixStream, fds: &[std::os::fd::BorrowedFd<'_>]) -> io::Result<usize> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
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

#[derive(Debug)]
struct BodyCredits {
    directory: File,
    slots: u8,
}

pub(crate) enum BodyCreditAdmission {
    Ready(Option<Arc<File>>),
    Wait(File),
}

// A slot covers both the encoded input and its framed output while the
// compute provider holds them, including the bounded witness suffix.
fn body_credit_write_limit() -> u64 {
    crate::LocalObjectStore::checked_record_total_len_u64(MAX_FRAME_INPUT as u64)
}

impl BodyCredits {
    fn discover(path: &Path) -> io::Result<Option<Self>> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let directory = match open(path, flags | OFlags::DIRECTORY, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        check_directory(&directory.metadata()?)?;
        let policy = openat(&directory, "limit", flags, Mode::empty()).map(File::from)?;
        Self::check_file(&policy)?;
        if policy.metadata()?.len() > 8 {
            return Err(invalid("body credit limit exceeds 8 bytes"));
        }
        let mut text = String::new();
        policy.take(8).read_to_string(&mut text)?;
        let slots = text.trim().parse::<u8>().ok().filter(|n| (1..=32).contains(n))
            .ok_or_else(|| invalid("body slot count must be between 1 and 32"))?;
        Ok(Some(Self { directory, slots }))
    }

    fn check_file(file: &File) -> io::Result<()> {
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
            return Err(invalid("body credit entries must be private root files"));
        }
        Ok(())
    }

    fn try_acquire(&self) -> io::Result<BodyCreditAdmission> {
        for index in 0..self.slots {
            // A new open description per attempt: cloning a file already
            // locked by this issuer would alias that same lock.
            let fd = openat(&self.directory, format!("slot-{index}"),
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty())?;
            let file = File::from(fd);
            Self::check_file(&file)?;
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(BodyCreditAdmission::Ready(Some(Arc::new(file)))),
                Err(rustix::io::Errno::WOULDBLOCK) => {},
                Err(error) => return Err(error.into()),
            }
        }
        Ok(BodyCreditAdmission::Wait(RetryClock::new()?.0))
    }
}

/// The mount owns sockets, not workers. All clients for one node use the
/// same service. Once admitted, a request does not retry I/O on disconnect.
#[derive(Clone, Debug)]
pub struct Client {
    directory: PathBuf,
    fence: Arc<Mutex<Option<File>>>,
    write_uncertain: Arc<AtomicBool>,
    frame_compute: bool,
    body_credits: Option<Arc<BodyCredits>>,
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
        let frame_compute = match directory.join(Lane::Frame.name()).symlink_metadata() {
            Ok(meta) if meta.file_type().is_socket() && meta.uid() == 0 && meta.mode() & 0o077 == 0 => {
                require_root(&connect_lane(directory, Lane::Frame, true)?)?;
                true
            }
            Ok(_) => return Err(invalid("host frame endpoint must be a private root socket")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        Ok(Some(Self {
            directory: directory.to_path_buf(), fence: Arc::new(Mutex::new(Some(fence()?))),
            write_uncertain: Arc::new(AtomicBool::new(false)), frame_compute,
            body_credits: BodyCredits::discover(&directory.join("body-slots"))?.map(Arc::new),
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

    pub(crate) fn admit_body_credit(&self, len: u64) -> io::Result<BodyCreditAdmission> {
        match &self.body_credits {
            Some(credits) if (1..=MAX_FRAME_INPUT as u64).contains(&len) => credits.try_acquire(),
            Some(_) => Err(invalid("detached input exceeds node body credit")),
            None => Ok(BodyCreditAdmission::Ready(None)),
        }
    }

    fn try_submit_write(&self, file: &File, input: Option<&File>, frame: &RequestFrame, credit: Option<&File>)
        -> io::Result<Option<UnixStream>>
    {
        self.write_allowed()?;
        let fence = self.import_fence()?;
        let mut borrowed = [file.as_fd(), fence.as_fd(), file.as_fd(), file.as_fd()];
        let len = match (input, credit) {
            (None, None) => 2,
            (Some(input), credit) => {
                borrowed[2] = input.as_fd();
                if let Some(credit) = credit { borrowed[3] = credit.as_fd(); }
                3 + usize::from(credit.is_some())
            }
            (None, Some(_)) => return Err(invalid("member sync takes no payload credit")),
        };
        try_submit(&self.directory, Lane::Write, &borrowed[..len], frame, || self.fence_uncertain())
    }

    pub(crate) fn begin_member_sync(&self, file: &File) -> io::Result<PendingWrite> {
        let mut frame = RequestFrame::new(&[]);
        frame.bytes[4..8].copy_from_slice(&MEMBER_SYNC.to_le_bytes());
        let mut pending = PendingWrite { client: self.clone(), completion: StatusRead::default(), credit: None,
            handoff: WriteHandoff::Unposted { file: file.try_clone()?, input: None, frame, retry: None } };
        pending.try_post()?;
        Ok(pending)
    }

    pub(crate) fn begin_selector_pair(&self, file: &File, bytes: &[u8; 2 * crate::store::raw_receipt_selection::LEN]) -> io::Result<PendingWrite> {
        let mut pending = self.stage_positioned_write(file, 0, bytes, false, None)?;
        let WriteHandoff::Unposted { frame, .. } = &mut pending.handoff else { unreachable!() };
        frame.bytes[4..8].copy_from_slice(&(1 | SELECTOR_PAIR).to_le_bytes());
        pending.try_post()?;
        Ok(pending)
    }

    pub(crate) fn begin_write(&self, file: &File, offset: u64, bytes: &[u8]) -> io::Result<PendingWrite> {
        self.begin_positioned_write(file, offset, bytes, false)
    }

    pub(crate) fn begin_stable_write(&self, file: &File, offset: u64, bytes: &[u8]) -> io::Result<PendingWrite> {
        self.begin_positioned_write(file, offset, bytes, true)
    }

    pub(crate) fn has_frame_compute(&self) -> bool { self.frame_compute }

    pub(crate) fn begin_frame_compute(&self, key: crate::ObjectKey, birth: u64, payload: &[u8], credit: Option<Arc<File>>) -> io::Result<PendingFrame> {
        if payload.is_empty() || payload.len() > MAX_FRAME_INPUT || birth == 0 {
            return Err(invalid("raw body frame input is outside the bound"));
        }
        let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
        let input = File::from(memfd_create("tidefs-frame-input", flags)?);
        let output = File::from(memfd_create("tidefs-frame-output", flags)?);
        input.write_all_at(payload, 0)?;
        seal_frame(&input)?;
        let mut frame = RequestFrame::new(&[(0, payload.len())]);
        frame.bytes[frame.len..frame.len + 8].copy_from_slice(&birth.to_le_bytes());
        frame.bytes[frame.len + 8..frame.len + FRAME_META].copy_from_slice(key.as_bytes());
        frame.len += FRAME_META;
        if credit.is_some() { frame.set_body_credit(); }
        let stream = try_submit_frame(&self.directory, &input, &output, &frame, credit.as_deref())?;
        let handoff = match stream {
            Some(stream) => FrameHandoff::Posted(stream),
            None => FrameHandoff::Parked { input, request: frame, retry: RetryClock::new()? },
        };
        let frame_len = crate::LocalObjectStore::checked_record_total_len_u64(payload.len() as u64);
        Ok(PendingFrame { directory: self.directory.clone(), handoff, output: Some(output), frame_len,
            completion: StatusRead::default(), credit })
    }

    pub(crate) fn stage_computed_write(&self, file: &File, offset: u64, frame: ComputedFrame, credit: Option<Arc<File>>) -> io::Result<PendingWrite> {
        self.stage_positioned_input(file, offset, frame.output, frame.len as usize, true, credit)
    }

    pub(crate) fn stage_stable_write(&self, file: &File, offset: u64, bytes: &[u8], credit: Option<Arc<File>>) -> io::Result<PendingWrite> {
        self.stage_positioned_write(file, offset, bytes, true, credit)
    }

    fn begin_positioned_write(&self, file: &File, offset: u64, bytes: &[u8], stable: bool) -> io::Result<PendingWrite> {
        let mut pending = self.stage_positioned_write(file, offset, bytes, stable, None)?;
        pending.try_post()?;
        Ok(pending)
    }

    fn stage_positioned_write(&self, file: &File, offset: u64, bytes: &[u8], stable: bool, credit: Option<Arc<File>>) -> io::Result<PendingWrite> {
        self.write_allowed()?;
        range_batch_len(&[(offset, bytes.len())])?;
        let input = File::from(memfd_create("tidefs-write-input", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
        input.write_all_at(bytes, 0)?;
        seal_frame(&input)?;
        self.stage_positioned_input(file, offset, input, bytes.len(), stable, credit)
    }

    fn stage_positioned_input(&self, file: &File, offset: u64, input: File, len: usize, stable: bool, credit: Option<Arc<File>>) -> io::Result<PendingWrite> {
        let ranges = [(offset, len)];
        range_batch_len(&ranges)?;
        let mut frame = RequestFrame::new(&ranges);
        if stable {
            frame.bytes[4..8].copy_from_slice(&(1 | STABLE_WRITE).to_le_bytes());
        }
        if credit.is_some() { frame.set_body_credit(); }
        let handoff = WriteHandoff::Unposted { file: file.try_clone()?, input: Some(input), frame, retry: None };
        Ok(PendingWrite { client: self.clone(), handoff, completion: StatusRead::default(), credit })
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

fn frame_seals() -> SealFlags {
    SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL
}

fn seal_frame(file: &File) -> io::Result<()> {
    fcntl_add_seals(file, frame_seals())?;
    Ok(())
}

pub(crate) struct ComputedFrame {
    output: File,
    len: u64,
    pub(crate) witness: [u8; WITNESS_BYTES],
}

impl ComputedFrame {
    pub(crate) fn file(&self) -> &File { &self.output }
}

enum FrameHandoff {
    Parked { input: File, request: RequestFrame, retry: RetryClock },
    Posted(UnixStream),
}

pub(crate) struct PendingFrame {
    directory: PathBuf,
    handoff: FrameHandoff,
    output: Option<File>,
    frame_len: u64,
    completion: StatusRead,
    credit: Option<Arc<File>>,
}

impl PendingFrame {
    pub(crate) fn fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        match &self.handoff {
            FrameHandoff::Parked { retry, .. } => retry.0.as_raw_fd(),
            FrameHandoff::Posted(stream) => stream.as_raw_fd(),
        }
    }

    pub(crate) fn poll(&mut self) -> io::Result<Option<ComputedFrame>> {
        let Some(output) = self.output.as_ref() else { return Ok(None); };
        let stream = match &mut self.handoff {
            FrameHandoff::Parked { input, request, retry } => {
                if !retry.expired()? { return Ok(None); }
                match try_submit_frame(&self.directory, input, output, request, self.credit.as_deref())? {
                    Some(stream) => self.handoff = FrameHandoff::Posted(stream),
                    None => { retry.arm()?; return Ok(None); }
                }
                return self.poll();
            }
            FrameHandoff::Posted(stream) => stream,
        };
        if !self.completion.poll(stream)? { return Ok(None); }
        if !fcntl_get_seals(output)?.contains(frame_seals()) || output.metadata()?.len() != self.frame_len + WITNESS_BYTES as u64 {
            return Err(invalid("raw frame output is unsealed or has the wrong length"));
        }
        let mut witness = [0; WITNESS_BYTES];
        output.read_exact_at(&mut witness, self.frame_len)?;
        Ok(Some(ComputedFrame { output: self.output.take().unwrap(), len: self.frame_len, witness }))
    }
}

enum WriteHandoff {
    Unposted { file: File, input: Option<File>, frame: RequestFrame, retry: Option<RetryClock> },
    Posted(UnixStream),
    Complete,
    Uncertain,
}

#[must_use = "a posted member write must finish before publication"]
pub(crate) struct PendingWrite {
    client: Client,
    handoff: WriteHandoff,
    completion: StatusRead,
    credit: Option<Arc<File>>,
}

impl PendingWrite {
    pub(crate) fn readiness(&self, out: &mut Vec<i32>) {
        use std::os::fd::AsRawFd;
        match &self.handoff {
            WriteHandoff::Unposted { retry, .. } => out.extend(retry.iter().map(|r| r.0.as_raw_fd())),
            WriteHandoff::Posted(stream) => out.push(stream.as_raw_fd()),
            WriteHandoff::Complete | WriteHandoff::Uncertain => {}
        }
    }

    pub(crate) fn is_complete(&self) -> bool {
        matches!(self.handoff, WriteHandoff::Complete)
    }

    pub(crate) fn check_post_ready(&mut self) -> io::Result<bool> {
        match &mut self.handoff {
            WriteHandoff::Unposted { retry: Some(retry), .. } => retry.expired(),
            WriteHandoff::Unposted { retry: None, .. } => Ok(true),
            _ => Ok(false),
        }
    }

    pub(crate) fn try_post(&mut self) -> io::Result<()> {
        let WriteHandoff::Unposted { file, input, frame, retry } = &mut self.handoff else { return Ok(()); };
        match self.client.try_submit_write(file, input.as_ref(), frame, self.credit.as_deref())? {
            Some(stream) => self.handoff = WriteHandoff::Posted(stream),
            None => match retry {
                Some(retry) => retry.arm()?,
                None => *retry = Some(RetryClock::new()?),
            },
        }
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> io::Result<bool> {
        if self.check_post_ready()? {
            self.try_post()?;
        }
        self.poll_posted()
    }

    pub(crate) fn poll_posted(&mut self) -> io::Result<bool> {
        let stream = match &mut self.handoff {
            WriteHandoff::Unposted { .. } => return Ok(false),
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
                WriteHandoff::Unposted { retry: Some(retry), .. } => retry.0.as_fd(),
                WriteHandoff::Unposted { retry: None, .. } => unreachable!(),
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

fn try_submit_frame(directory: &Path, input: &File, output: &File, frame: &RequestFrame,
    credit: Option<&File>) -> io::Result<Option<UnixStream>> {
    let borrowed = [input.as_fd(), output.as_fd(), credit.unwrap_or(input).as_fd()];
    try_submit(directory, Lane::Frame, &borrowed[..2 + usize::from(credit.is_some())], frame, || {})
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

fn execute(stream: &mut UnixStream, lane: Lane, bytes: &mut [u8]) -> io::Result<usize> {
    let mut header = [0; HEADER];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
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
    if !(1..=4).contains(&files.len()) {
        return Err(invalid("incorrect positioned I/O descriptor count"));
    }
    let member = files[0].metadata()?.file_type();
    if !member.is_file() && !member.is_block_device() {
        return Err(invalid("positioned I/O requires a file or block device"));
    }
    stream.read_exact(&mut header[rx.bytes..])?;
    let control = u32::from_le_bytes(header[4..8].try_into().unwrap());
    if control & MEMBER_SYNC != 0 {
        let [file, _fence] = files.as_slice() else { return Err(invalid("member sync requires import custody")); };
        if header[..4] != VERSION || control != MEMBER_SYNC || !matches!(lane, Lane::Write) {
            return Err(invalid("invalid member sync request"));
        }
        file.sync_all()?;
        return Ok(0);
    }
    let stable = control & STABLE_WRITE != 0;
    let credit = control & BODY_CREDIT != 0;
    let selector = control & SELECTOR_PAIR != 0;
    let count = (control & !(STABLE_WRITE | BODY_CREDIT | SELECTOR_PAIR)) as usize;
    let _credit = if credit {
        let expected = match lane { Lane::Frame => 3, Lane::Write if stable => 4, _ => 0 };
        if files.len() != expected { return Err(invalid("body credit does not match the lane")); }
        let held = files.pop().expect("body credit descriptor");
        BodyCredits::check_file(&held)?;
        Some(held)
    } else { None };
    if header[..4] != VERSION || !(1..=MAX_RANGES).contains(&count)
        || (stable && !matches!(lane, Lane::Write))
        || (selector && (!matches!(lane, Lane::Write) || stable || credit || count != 1))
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
    if credit && matches!(lane, Lane::Write) && total as u64 > body_credit_write_limit() {
        return Err(invalid("positioned write exceeds node body credit"));
    }
    if selector {
        use crate::store::raw_receipt_selection::{execute_pair, LEN};
        let [file, _fence, input] = files.as_slice() else { return Err(invalid("selector pair requires import custody")); };
        if ranges[0] != (0, 2 * LEN) || input.metadata()?.len() != (2 * LEN) as u64
            || !fcntl_get_seals(input)?.contains(frame_seals())
        {
            return Err(invalid("invalid selector pair input"));
        }
        let mut request = [0; 2 * LEN];
        input.read_exact_at(&mut request, 0)?;
        execute_pair(file, request[..LEN].try_into().unwrap(), request[LEN..].try_into().unwrap())?;
        return Ok(0);
    }

    if matches!(lane, Lane::Frame) {
        let [input, output] = files.as_slice() else { return Err(invalid("frame compute takes only input and output")); };
        if count != 1 || ranges[0].0 != 0 || total > MAX_FRAME_INPUT
            || input.metadata()?.len() != total as u64
            || !fcntl_get_seals(input)?.contains(frame_seals())
            || !fcntl_get_seals(output)?.is_empty() || output.metadata()?.len() != 0
        {
            return Err(invalid("invalid raw frame compute buffers"));
        }
        let mut meta = [0; FRAME_META];
        stream.read_exact(&mut meta)?;
        let birth = u64::from_le_bytes(meta[..8].try_into().unwrap());
        if birth == 0 { return Err(invalid("zero raw frame birth")); }
        let key = crate::ObjectKey::from_bytes32(meta[8..].try_into().unwrap());
        let input_bytes = &mut bytes[..total];
        input.read_exact_at(input_bytes, 0)?;
        let (frame, witness) = crate::store::compute_raw_body_frame(key, birth, input_bytes)
            .map_err(|_| invalid("raw frame preparation failed"))?;
        output.write_all_at(&frame, 0)?;
        output.write_all_at(&witness, frame.len() as u64)?;
        seal_frame(output)?;
        return Ok(0);
    }

    match (lane, files.as_slice()) {
        (Lane::Read, [file, output]) => {
            let mut at = 0;
            for &(offset, len) in ranges.iter() {
                let mut copied = 0;
                while copied < len {
                    let take = bytes.len().min(len - copied);
                    let part = &mut bytes[..take];
                    file.read_exact_at(part, offset + copied as u64)?;
                    output.write_all_at(part, at)?;
                    copied += take;
                    at += take as u64;
                }
            }
            Ok(0)
        }
        (Lane::Read, [file]) if count == 1 && total <= INLINE_BYTES => {
            // Exactly one fresh 1 KiB response fits in the socket even if
            // ingress has not taken its next scheduling turn.
            file.read_exact_at(&mut bytes[..total], ranges[0].0)?;
            Ok(total)
        }
        // The import description stays held until the whole operation is terminal.
        (Lane::Write, [file, _fence, input]) if count == 1 => {
            // After a stable barrier, large writes reread their expected
            // bytes from the input. It cannot change between those passes.
            if !fcntl_get_seals(input)?.contains(frame_seals()) {
                return Err(invalid("positioned write requires immutable input"));
            }
            let length = input.metadata()?.len();
            if length != total as u64 && (!stable || length != (total + WITNESS_BYTES) as u64) {
                return Err(invalid("positioned write input has the wrong length"));
            }
            let offset = ranges[0].0;
            let small = total <= bytes.len();
            let mut at = 0;
            while at < total {
                let take = bytes.len().min(total - at);
                let part = &mut bytes[..take];
                input.read_exact_at(part, at as u64)?;
                file.write_all_at(part, offset + at as u64)?;
                at += take;
            }
            if stable {
                file.sync_data()?;
                let mut observed = [0; VERIFY_SCRATCH];
                let mut at = 0;
                while at < total {
                    let take = VERIFY_SCRATCH.min(total - at);
                    let expected = if small {
                        &bytes[at..at + take]
                    } else {
                        input.read_exact_at(&mut bytes[..take], at as u64)?;
                        &bytes[..take]
                    };
                    let part = &mut observed[..take];
                    file.read_exact_at(part, offset + at as u64)?;
                    if part != expected {
                        return Err(invalid("stable write readback differs"));
                    }
                    at += take;
                }
            }
            Ok(0)
        }
        _ => Err(invalid("positioned I/O does not match its lane")),
    }
}

fn serve(listener: &UnixListener, lane: Lane) -> io::Result<()> {
    let size = if matches!(lane, Lane::Frame) { MAX_FRAME_INPUT } else { MEDIA_SCRATCH };
    let mut bytes = vec![0; size].into_boxed_slice();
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
pub fn run(directory: &Path, read_workers: usize, write_workers: usize, frame_workers: usize) -> io::Result<()> {
    if rustix::process::geteuid().as_raw() != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "host I/O requires root"));
    }
    check_directory(&directory.symlink_metadata()?)?;
    if !(1..=16).contains(&read_workers) || !(1..=16).contains(&write_workers) || frame_workers > 16 {
        return Err(invalid("host I/O worker limits are 1..=16 (frame may be disabled)"));
    }
    let mut listeners = Vec::new();
    for (lane, width) in [(Lane::Read, read_workers), (Lane::Write, write_workers), (Lane::Frame, frame_workers)] {
        if width == 0 { continue; }
        let path = directory.join(lane.name());
        let listener = UnixListener::bind(&path)?;
        if matches!(lane, Lane::Frame) {
            // Fixed host admission envelope. An unsubmitted compute request
            // remains owned by its two-slot Pool, outside either media lane.
            rustix::net::listen(&listener, 8)?;
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        listeners.push((lane, listener, width));
    }
    let mut workers = Vec::new();
    for (lane, listener, width) in listeners {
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
