// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Host-scoped positioned I/O. Callers retain selection and publication.

use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};

const VERSION: [u8; 4] = *b"TFI1";
const HEADER: usize = 16;
const MAX_BYTES: usize = 16 * 1024 * 1024;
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

fn range_header(offset: u64, len: usize) -> io::Result<[u8; HEADER]> {
    if len == 0 || len > MAX_BYTES || offset > i64::MAX as u64 - len as u64 {
        return Err(invalid("positioned I/O is outside the request bound"));
    }
    let mut header = [0; HEADER];
    header[..4].copy_from_slice(&VERSION);
    header[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    header[8..].copy_from_slice(&offset.to_le_bytes());
    Ok(header)
}

/// The mount owns sockets, not workers. All clients for one node use the
/// same service. Once admitted, a request does not retry I/O on disconnect.
#[derive(Clone, Debug)]
pub struct Client {
    directory: PathBuf,
    fence: std::sync::Arc<File>,
}

impl Client {
    pub fn new(directory: PathBuf, fence: File) -> Self {
        Self { directory, fence: std::sync::Arc::new(fence) }
    }

    fn start(&self, lane: Lane, file: &File, fence: Option<&File>, offset: u64, len: usize) -> io::Result<UnixStream> {
        let header = range_header(offset, len)?;
        let mut stream = UnixStream::connect(self.directory.join(lane.name()))?;
        require_root(&stream)?;
        let descriptors = [file.as_fd(), fence.unwrap_or(file).as_fd()];
        let count = if fence.is_some() { 2 } else { 1 };
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(&descriptors[..count])) {
            return Err(invalid("could not carry the positioned I/O descriptors"));
        }
        let sent = sendmsg(&stream, &[IoSlice::new(&header)], &mut ancillary, SendFlags::NOSIGNAL)?;
        if sent == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        stream.write_all(&header[sent..])?;
        Ok(stream)
    }

    pub(crate) fn begin_read(&self, file: &File, offset: u64, len: usize) -> io::Result<PendingRead> {
        let stream = self.start(Lane::Read, file, None, offset, len)?;
        stream.set_nonblocking(true)?;
        Ok(PendingRead { stream, status: [0; 4], header_read: 0, bytes: vec![0; len], received: 0 })
    }

    pub fn read_exact_at(&self, file: &File, out: &mut [u8], offset: u64) -> io::Result<()> {
        for (index, chunk) in out.chunks_mut(MAX_BYTES).enumerate() {
            let start = offset.checked_add((index * MAX_BYTES) as u64)
                .ok_or_else(|| invalid("positioned read offset overflow"))?;
            let mut stream = self.start(Lane::Read, file, None, start, chunk.len())?;
            status(&mut stream)?;
            stream.read_exact(chunk)?;
        }
        Ok(())
    }

    /// `fence` is an open description with a Pool import lock held, not a
    /// pathname. SCM_RIGHTS retains the lock beyond the submitting PID.
    pub fn write_all_at(&self, file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
        for (index, chunk) in bytes.chunks(MAX_BYTES).enumerate() {
            let start = offset.checked_add((index * MAX_BYTES) as u64)
                .ok_or_else(|| invalid("positioned write offset overflow"))?;
            let mut stream = self.start(Lane::Write, file, Some(&self.fence), start, chunk.len())?;
            stream.write_all(chunk)?;
            status(&mut stream)?;
        }
        Ok(())
    }
}

pub(crate) struct PendingRead {
    stream: UnixStream,
    status: [u8; 4],
    header_read: usize,
    bytes: Vec<u8>,
    received: usize,
}

impl PendingRead {
    pub(crate) fn fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.stream)
    }

    pub(crate) fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        fn fill(stream: &mut UnixStream, out: &mut [u8], at: &mut usize) -> io::Result<bool> {
            while *at < out.len() {
                match stream.read(&mut out[*at..]) {
                    Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                    Ok(n) => *at += n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                    Err(error) => return Err(error),
                }
            }
            Ok(true)
        }
        if !fill(&mut self.stream, &mut self.status, &mut self.header_read)? {
            return Ok(None);
        }
        decode_status(self.status)?;
        if !fill(&mut self.stream, &mut self.bytes, &mut self.received)? {
            return Ok(None);
        }
        Ok(Some(std::mem::take(&mut self.bytes)))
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

fn execute(stream: &mut UnixStream, lane: Lane) -> io::Result<Vec<u8>> {
    let mut header = [0; HEADER];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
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
    let count = if matches!(lane, Lane::Write) { 2 } else { 1 };
    if files.len() != count {
        return Err(invalid("incorrect positioned I/O descriptor count"));
    }
    let member = files[0].metadata()?.file_type();
    if !member.is_file() && !member.is_block_device() {
        return Err(invalid("positioned I/O requires a file or block device"));
    }
    stream.read_exact(&mut header[rx.bytes..])?;
    let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    let offset = u64::from_le_bytes(header[8..].try_into().unwrap());
    if header != range_header(offset, length)? {
        return Err(invalid("unsupported positioned I/O request"));
    }
    let mut bytes = vec![0; length];
    match lane {
        Lane::Read => files[0].read_exact_at(&mut bytes, offset)?,
        Lane::Write => {
            stream.read_exact(&mut bytes)?;
            files[0].write_all_at(&bytes, offset)?;
            bytes.clear();
        }
    }
    // The delegated open description is held until the data syscall returns.
    drop(files);
    Ok(bytes)
}

fn serve(listener: &UnixListener, lane: Lane) -> io::Result<()> {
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
        match execute(&mut stream, lane) {
            Ok(bytes) => {
                let _ = stream.write_all(&0_i32.to_le_bytes()).and_then(|()| stream.write_all(&bytes));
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
    let meta = directory.symlink_metadata()?;
    if rustix::process::geteuid().as_raw() != 0 || !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(invalid("host I/O directory must be private and root-owned"));
    }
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
