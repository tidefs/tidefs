// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Experimental sealed first-unit hashing service. It never acquires raw custody.
use super::{invalid, FrameReadKind, MAX_SMALL_FRAME, UNIT_BYTES, UNIT_HEAD, UNIT_TAIL};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{bind, connect, listen, recvmsg, sendmsg, socket_with, AddressFamily,
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::{pidfd_open, Pid, PidfdFlags};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use tidefs_linux_fsverity::SealedReadMap;

const LANE: &str = "unit-verify";
const JOB: usize = 5 * 8;
const RESULT: usize = JOB + 1 + 32;
const BACKLOG: i32 = 8;

fn job(id: u64, output: &File, len: usize, start: usize) -> io::Result<[u8; JOB]> {
    let meta = output.metadata()?;
    let mut wire = [0; JOB];
    for (field, value) in wire.chunks_exact_mut(8).zip([id, meta.dev(), meta.ino(), len as u64, start as u64]) {
        field.copy_from_slice(&value.to_le_bytes());
    }
    Ok(wire)
}

fn alive(fd: &OwnedFd) -> io::Result<bool> {
    let mut fds = [PollFd::new(fd, PollFlags::IN)];
    let instant = Timespec { tv_sec: 0, tv_nsec: 0 };
    loop {
        match poll(&mut fds, Some(&instant)) {
            Err(rustix::io::Errno::INTR) => continue,
            result => return Ok(result? == 0),
        }
    }
}

pub(super) struct Verifier {
    path: PathBuf,
    pid: Pid,
    uid: u32,
    life: OwnedFd,
}

impl Verifier {
    // The QA supervisor supplies an independently selected dedicated uid/pid.
    // A replacement may not silently take over an already initialized owner.
    pub(super) fn selected() -> io::Result<Option<&'static Self>> {
        static SERVICE: OnceLock<io::Result<Option<Verifier>>> = OnceLock::new();
        match SERVICE.get_or_init(|| {
            let Some(directory) = std::env::var_os("TIDEFS_EXPERIMENT_HOST_VERIFY_DIR") else { return Ok(None); };
            let pid = std::env::var("TIDEFS_EXPERIMENT_HOST_VERIFY_PID").ok()
                .and_then(|v| v.parse::<i32>().ok()).filter(|p| *p > 1).and_then(Pid::from_raw)
                .ok_or_else(|| invalid("verifier needs a supervisor-selected process"))?;
            let uid = std::env::var("TIDEFS_EXPERIMENT_HOST_VERIFY_UID").ok()
                .and_then(|v| v.parse::<u32>().ok()).filter(|uid| *uid != 0)
                .ok_or_else(|| invalid("verifier needs a dedicated non-root uid"))?;
            let life = pidfd_open(pid, PidfdFlags::empty())?;
            Ok(Some(Self { path: PathBuf::from(directory).join(LANE), pid, uid, life }))
        }) {
            Ok(service) => Ok(service.as_ref()),
            Err(_) => Err(invalid("configured verifier identity is invalid")),
        }
    }

    pub(super) fn post(&'static self, output: &File, len: usize, receipt: usize) -> io::Result<PendingHash> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| invalid("verifier request identity exhausted"))?;
        let frame = FrameReadKind::FirstUnit.checked_len([(0, receipt), (0, UNIT_HEAD)])?;
        if len != frame || !alive(&self.life)? { return Err(invalid("verifier is not available")); }
        let wire = job(id, output, len, receipt + UNIT_HEAD - UNIT_BYTES)?;
        let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
        connect(&fd, &SocketAddrUnix::new(&self.path)?)?;
        let stream = UnixStream::from(fd);
        let credential = rustix::net::sockopt::socket_peercred(&stream)?;
        if credential.pid != self.pid || credential.uid.as_raw() != self.uid || !alive(&self.life)? {
            return Err(invalid("verifier service identity changed"));
        }
        let rights = [output.as_fd()];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(&rights)) {
            return Err(invalid("verifier descriptor does not fit"));
        }
        if sendmsg(&stream, &[IoSlice::new(&wire)], &mut ancillary, SendFlags::NOSIGNAL)? != JOB {
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        Ok(PendingHash { stream, wire, service: self, result: [0; RESULT], received: 0, broken: false })
    }
}

pub(super) struct PendingHash {
    stream: UnixStream,
    wire: [u8; JOB],
    service: &'static Verifier,
    result: [u8; RESULT],
    received: usize,
    broken: bool,
}

impl PendingHash {
    pub(super) fn readiness(&self) -> BorrowedFd<'_> {
        if self.broken { self.service.life.as_fd() } else { self.stream.as_fd() }
    }

    pub(super) fn poll(&mut self) -> io::Result<Option<[u8; 32]>> {
        while !self.broken && self.received < RESULT {
            match self.stream.read(&mut self.result[self.received..]) {
                Ok(0) => self.broken = true,
                Ok(n) => self.received += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(_) => self.broken = true,
            }
        }
        if self.broken {
            // EOF alone is not proof that the service discarded the job.
            if alive(&self.service.life).unwrap_or(true) { return Ok(None); }
            return Err(invalid("verifier exited without a result"));
        }
        if self.result[..JOB] != self.wire || self.result[JOB] != 1 {
            return Err(invalid("verifier refused or returned a different job"));
        }
        Ok(Some(self.result[JOB + 1..].try_into().unwrap()))
    }
}

fn receive(stream: &mut UnixStream) -> io::Result<([u8; JOB], File)> {
    let mut wire = [0; JOB];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let rx = recvmsg(&*stream, &mut [IoSliceMut::new(&mut wire)], &mut ancillary, RecvFlags::CMSG_CLOEXEC)?;
    let mut files = ancillary.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(files) => Some(files),
        _ => None,
    }).flatten();
    let file = files.next().ok_or_else(|| invalid("missing verifier descriptor"))?;
    if files.next().is_some() || rx.bytes == 0 || rx.flags.intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC) {
        return Err(invalid("invalid verifier request"));
    }
    stream.read_exact(&mut wire[rx.bytes..])?;
    Ok((wire, File::from(file)))
}

fn digest(wire: &[u8; JOB], file: &File) -> io::Result<[u8; 32]> {
    let field = |i: usize| u64::from_le_bytes(wire[i * 8..(i + 1) * 8].try_into().unwrap());
    let len = usize::try_from(field(3)).map_err(|_| invalid("invalid verifier file length"))?;
    let start = usize::try_from(field(4)).map_err(|_| invalid("invalid verifier byte range"))?;
    if !(1..=MAX_SMALL_FRAME).contains(&start.saturating_sub(UNIT_HEAD - UNIT_BYTES))
        || start.checked_add(UNIT_BYTES + UNIT_TAIL) != Some(len)
        || job(field(0), file, len, start)? != *wire
    {
        return Err(invalid("verifier descriptor or range changed"));
    }
    let map = SealedReadMap::new(file, len)?;
    Ok(*blake3::hash(&map.as_slice()[start..start + UNIT_BYTES]).as_bytes())
}

/// Experimental service. The QA supervisor owns the private directory and
/// launches this program with its dedicated non-root user and no descendants.
pub fn run(directory: &Path, workers: usize) -> io::Result<()> {
    if !(1..=8).contains(&workers) || rustix::process::geteuid().as_raw() == 0 {
        return Err(invalid("unit verifier needs a dedicated non-root uid and 1..=8 workers"));
    }
    let bound = socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None)?;
    bind(&bound, &SocketAddrUnix::new(directory.join(LANE))?)?;
    listen(&bound, BACKLOG)?;
    let listener = UnixListener::from(bound);
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..workers).map(|_| scope.spawn(|| -> io::Result<()> {
            loop {
                let (mut stream, _) = match listener.accept() {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => result?,
                };
                if super::root_peer(&stream).is_err()
                    || stream.set_read_timeout(Some(super::FRAME_TIMEOUT)).is_err()
                    || stream.set_write_timeout(Some(super::FRAME_TIMEOUT)).is_err()
                { continue; }
                let mut result = [0; RESULT];
                if let Ok((wire, file)) = receive(&mut stream) {
                    result[..JOB].copy_from_slice(&wire);
                    if let Ok(hash) = digest(&wire, &file) {
                        result[JOB] = 1;
                        result[JOB + 1..].copy_from_slice(&hash);
                    }
                }
                // Full status is the receipt for releasing descriptor custody.
                let _ = stream.write_all(&result);
            }
        })).collect();
        for thread in threads {
            thread.join().map_err(|_| io::Error::other("verifier worker panicked"))??;
        }
        Ok(())
    })
}
