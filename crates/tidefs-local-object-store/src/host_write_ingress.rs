// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Experimental host WRITE ingress for ordinary positioned FUSE requests.
//! The worker has no Pool member, import claim, or dirty admission authority.

use rustix::fs::{flock, FlockOperation};
use rustix::net::{
    accept, bind, connect, listen, recvmsg, sendmsg, socket_with, sockopt, AddressFamily,
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType,
};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const MAX_BODY: usize = 4096;
const TAG_BYTES: usize = 8;
const SLOTS: usize = 2;
const SOCKET: &str = "write-ingress";

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn private_directory(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o077 == 0 {
        return Ok(());
    }
    Err(invalid("WRITE lane needs a private root directory"))
}

fn peer(fd: &OwnedFd) -> io::Result<()> {
    if sockopt::socket_peercred(fd)?.uid.as_raw() == 0 {
        return Ok(());
    }
    Err(invalid("WRITE lane needs a root peer"))
}

fn slot_path(directory: &Path, index: usize) -> PathBuf {
    directory.join(format!("write-slot-{index}"))
}

/// One statically funded payload slot. The worker temporarily shares the
/// same open description, so an owner exit does not unlock a queued body.
pub struct Lease {
    socket: PathBuf,
    file: File,
}

impl Lease {
    pub fn open(directory: &Path, index: usize) -> io::Result<Self> {
        private_directory(directory)?;
        if index >= SLOTS { return Err(invalid("invalid WRITE reservation")); }
        let file = OpenOptions::new().read(true).write(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(slot_path(directory, index))?;
        let meta = file.metadata()?;
        if !(meta.is_file() && meta.uid() == 0 && meta.mode() & 0o077 == 0) {
            return Err(invalid("invalid WRITE slot file"));
        }
        flock(&file, FlockOperation::NonBlockingLockExclusive)?;
        Ok(Self { socket: directory.join(SOCKET), file })
    }

    pub fn post(&self, tag: u64, body: &[u8]) -> io::Result<Pending> {
        if body.is_empty() || body.len() > MAX_BODY { return Err(invalid("WRITE length")); }
        let fd = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK, None)?;
        connect(&fd, &SocketAddrUnix::new(&self.socket)?)?;
        peer(&fd)?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut rights = SendAncillaryBuffer::new(&mut space);
        let fds = [self.file.as_fd()];
        if !rights.push(SendAncillaryMessage::ScmRights(&fds)) {
            return Err(invalid("WRITE slot descriptor"));
        }
        let bytes = sendmsg(&fd, &[IoSlice::new(&tag.to_le_bytes()), IoSlice::new(body)],
            &mut rights, SendFlags::NOSIGNAL)?;
        if bytes != TAG_BYTES + body.len() { return Err(invalid("short WRITE packet")); }
        Ok(Pending(fd))
    }
}

pub struct Pending(OwnedFd);

impl Pending {
    pub fn fd(&self) -> BorrowedFd<'_> { self.0.as_fd() }

    /// Receive one exact terminal packet. A lost or malformed result is not
    /// a grant to reuse the owner's slot.
    pub fn collect(&self, tag: u64, body: &[u8]) -> io::Result<()> {
        let mut buf = [0; TAG_BYTES + MAX_BODY];
        let mut ancillary = RecvAncillaryBuffer::default();
        let msg = recvmsg(&self.0, &mut [IoSliceMut::new(&mut buf)], &mut ancillary, RecvFlags::empty())?;
        if msg.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
            || msg.bytes != TAG_BYTES + body.len()
            || buf[..TAG_BYTES] != tag.to_le_bytes()
            || buf[TAG_BYTES..msg.bytes] != *body
        {
            return Err(invalid("unverified WRITE completion"));
        }
        Ok(())
    }
}

fn work(fd: &OwnedFd, slots: &[(u64, u64); SLOTS], directory: &Path) -> io::Result<()> {
    peer(fd)?;
    let limit = Some(std::time::Duration::from_secs(2));
    sockopt::set_socket_timeout(fd, sockopt::Timeout::Recv, limit)?;
    sockopt::set_socket_timeout(fd, sockopt::Timeout::Send, limit)?;
    let mut body = [0; TAG_BYTES + MAX_BODY];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let msg = recvmsg(fd, &mut [IoSliceMut::new(&mut body)], &mut ancillary, RecvFlags::CMSG_CLOEXEC)?;
    let slot = {
        let mut rights = ancillary.drain().flat_map(|c| match c {
            RecvAncillaryMessage::ScmRights(fds) => Some(fds), _ => None,
        }).flatten();
        let first = rights.next().ok_or_else(|| invalid("missing WRITE slot"))?;
        if rights.next().is_some() || msg.bytes <= TAG_BYTES
            || msg.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
        {
            return Err(invalid("invalid WRITE packet"));
        }
        File::from(first)
    };
    let meta = slot.metadata()?;
    let index = slots.iter().position(|&id| id == (meta.dev(), meta.ino()))
        .ok_or_else(|| invalid("unknown WRITE slot"))?;
    if let Some(gate) = std::env::var_os("TIDEFS_TEST_WRITE_INGRESS_HOLD") {
        if index == 0 {
            use std::io::Read;
            match File::create_new(directory.join("write-held")) {
                Ok(_) => {
                    let mut action = [0];
                    File::open(gate)?.read_exact(&mut action)?;
                    if action != [b'+'] { return Err(invalid("WRITE gate refused")); }
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
    // Only the owner can accept and dirty the exact bytes. Retire the
    // transferred slot before replying; worker-side storage is bounded.
    drop(slot);
    let mut no_rights = SendAncillaryBuffer::default();
    let sent = sendmsg(fd, &[IoSlice::new(&body[..msg.bytes])], &mut no_rights, SendFlags::NOSIGNAL)?;
    if sent != msg.bytes { return Err(invalid("short WRITE result")); }
    Ok(())
}

/// Serve the one experimental WRITE endpoint for two funded Pool mounts.
pub fn run(directory: &Path, workers: usize) -> io::Result<()> {
    private_directory(directory)?;
    if !(1..=SLOTS).contains(&workers) || rustix::process::geteuid().as_raw() != 0 {
        return Err(invalid("invalid WRITE lane worker count or identity"));
    }
    let mut slots = [(0, 0); SLOTS];
    for (index, id) in slots.iter_mut().enumerate() {
        let meta = slot_path(directory, index).symlink_metadata()?;
        if !(meta.is_file() && meta.uid() == 0 && meta.mode() & 0o077 == 0) {
            return Err(invalid("invalid WRITE slot file"));
        }
        *id = (meta.dev(), meta.ino());
    }
    if slots[0] == slots[1] { return Err(invalid("aliased WRITE slots")); }
    let listener = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
    let path = directory.join(SOCKET);
    bind(&listener, &SocketAddrUnix::new(&path)?)?;
    std::fs::set_permissions(path, Permissions::from_mode(0o600))?;
    listen(&listener, SLOTS as i32)?;
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                match accept(&listener) {
                    Ok(fd) => { let _ = work(&fd, &slots, directory); }
                    Err(error) if error == rustix::io::Errno::INTR => {}
                    Err(error) => { eprintln!("WRITE ingress accept: {error}"); break; }
                }
            });
        }
    });
    Err(invalid("WRITE service stopped"))
}
