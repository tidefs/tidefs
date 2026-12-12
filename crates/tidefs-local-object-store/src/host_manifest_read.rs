// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded host read workers. Members and import claims are lent, never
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

const MAGIC: [u8; 4] = *b"TMR1";
const MAX_FRAME: usize = 9 * 1024;
const REQUEST_BYTES: usize = 4 + 2 * 12;
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn root_peer(stream: &UnixStream) -> io::Result<()> {
    if rustix::net::sockopt::socket_peercred(stream)?.uid.as_raw() == 0 {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "host read requires a root peer"))
}

fn private_directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(invalid("host read directory must be private and root-owned"))
}

fn output_seals() -> SealFlags {
    SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL
}

fn check_ranges(ranges: [(u64, usize); 2]) -> io::Result<usize> {
    for (offset, len) in ranges {
        if !(1..=MAX_FRAME).contains(&len) || offset > i64::MAX as u64 - len as u64 {
            return Err(invalid("host manifest range outside the admitted bound"));
        }
    }
    Ok(ranges[0].1 + ranges[1].1)
}

/// One submitted read. The socket becomes readable only after the worker
/// drops its member, import lock and output descriptors. The import lock
/// protects takeover even if the submitting owner exits without polling.
pub struct PendingManifestFrames {
    stream: UnixStream,
    output: File,
    len: usize,
    status: [u8; 4],
    received: usize,
}

impl PendingManifestFrames {
    /// Register this descriptor until the reply or EOF has been consumed.
    pub fn readiness(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }

    /// Wait for terminal custody without consuming or validating any payload.
    /// A valid reply or EOF is terminal; a timed-out wait is not.
    pub fn drain(&mut self, timeout: Duration) -> io::Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        self.stream.set_nonblocking(false)?;
        while self.received < self.status.len() {
            let wait = deadline.saturating_duration_since(std::time::Instant::now());
            if wait.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            self.stream.set_read_timeout(Some(wait))?;
            match self.stream.read(&mut self.status[self.received..]) {
                Ok(0) => break,
                Ok(count) => self.received += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Receive both exact frames, with no retry on media when custody was lent.
    pub fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        while self.received < self.status.len() {
            match self.stream.read(&mut self.status[self.received..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => self.received += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        match i32::from_le_bytes(self.status) {
            0 => (),
            errno if errno > 0 => return Err(io::Error::from_raw_os_error(errno)),
            _ => return Err(invalid("invalid host manifest status")),
        }
        if !fcntl_get_seals(&self.output)?.contains(output_seals()) || self.output.metadata()?.len() != self.len as u64 {
            return Err(invalid("host manifest output is not sealed at the exact size"));
        }
        let mut frames = vec![0; self.len];
        self.output.read_exact_at(&mut frames, 0)?;
        Ok(Some(frames))
    }
}

/// Submit two already selected physical frames on the same member. A full
/// socket backlog fails without transferring custody; no caller waits here.
pub fn post(directory: &Path, member: &File, import_fence: &File, ranges: [(u64, usize); 2])
    -> io::Result<PendingManifestFrames>
{
    let len = check_ranges(ranges)?;
    let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
    connect(&fd, &SocketAddrUnix::new(directory.join("manifest-read"))?)?;
    let stream = UnixStream::from(fd);
    root_peer(&stream)?;
    let output: File = memfd_create("tidefs-manifest-output", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();
    let mut request = [0; REQUEST_BYTES];
    request[..4].copy_from_slice(&MAGIC);
    for (row, (offset, len)) in request[4..].chunks_exact_mut(12).zip(ranges) {
        row[..8].copy_from_slice(&offset.to_le_bytes());
        row[8..].copy_from_slice(&(len as u32).to_le_bytes());
    }
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    let files = [member.as_fd(), import_fence.as_fd(), output.as_fd()];
    if !ancillary.push(SendAncillaryMessage::ScmRights(&files)) {
        return Err(invalid("host manifest descriptors do not fit"));
    }
    if sendmsg(&stream, &[IoSlice::new(&request)], &mut ancillary, SendFlags::NOSIGNAL)? != request.len() {
        // Never finish a partial request. Closing before a complete frame
        // makes the server discard the descriptors without issuing media I/O.
        return Err(invalid("partial host manifest request"));
    }
    Ok(PendingManifestFrames { stream, output, len, status: [0; 4], received: 0 })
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
    fcntl_add_seals(output, output_seals())?;
    Ok(())
}

fn serve_request(stream: &mut UnixStream) -> io::Result<()> {
    root_peer(stream)?;
    stream.set_read_timeout(Some(FRAME_TIMEOUT))?;
    let mut request = [0; REQUEST_BYTES];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let rx = recvmsg(&*stream, &mut [IoSliceMut::new(&mut request)], &mut ancillary, RecvFlags::CMSG_CLOEXEC)?;
    let mut files = ancillary.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(files) => Some(files),
        _ => None,
    }).flatten().map(File::from);
    let [member, _fence, output] = [files.next(), files.next(), files.next()].map(|file| file.ok_or_else(|| invalid("missing host manifest descriptor")));
    let (member, _fence, output) = (member?, _fence?, output?);
    if files.next().is_some() || rx.bytes == 0 || rx.flags.intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC) {
        return Err(invalid("truncated host manifest request"));
    }
    stream.read_exact(&mut request[rx.bytes..])?;
    if request[..4] != MAGIC {
        return Err(invalid("unknown host manifest request"));
    }
    let mut ranges = [(0, 0); 2];
    for ((offset, len), row) in ranges.iter_mut().zip(request[4..].chunks_exact(12)) {
        *offset = u64::from_le_bytes(row[..8].try_into().unwrap());
        *len = u32::from_le_bytes(row[8..].try_into().unwrap()) as usize;
    }
    check_ranges(ranges)?;
    let member_kind = member.metadata()?.file_type();
    if !(member_kind.is_file() || member_kind.is_block_device())
        || fcntl_getfl(&member)?.intersects(OFlags::WRONLY | OFlags::RDWR | OFlags::PATH)
        || output.metadata()?.len() != 0 || !fcntl_get_seals(&output)?.is_empty()
    {
        return Err(invalid("unexpected host manifest descriptor rights"));
    }
    copy_frames(&member, &output, ranges)
}

/// Serve a single host endpoint, shared by every Pool process that connects.
/// The kernel backlog and this fixed worker count bound unconsumed requests.
pub fn run(directory: &Path, workers: usize) -> io::Result<()> {
    private_directory(directory)?;
    if !(1..=16).contains(&workers) || rustix::process::geteuid().as_raw() != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "host manifest read needs root and 1..=16 workers"));
    }
    let path = directory.join("manifest-read");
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
                    if stream.set_write_timeout(Some(FRAME_TIMEOUT)).is_err() {
                        continue;
                    }
                    // serve_request drops all received descriptors before this reply.
                    let status = match serve_request(&mut stream) {
                        Ok(()) => 0,
                        Err(error) => error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error()),
                    };
                    let _ = stream.write_all(&status.to_le_bytes());
                }
            }));
        }
        for lane in lanes {
            lane.join().map_err(|_| io::Error::other("host manifest read worker panicked"))??;
        }
        Ok(())
    })
}
