// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable Linux exec probe, with no pathname supplied to the worker.

use rustix::net::{
    recvmsg, sendmsg, shutdown, socketpair,
    sockopt::{set_socket_timeout, Timeout},
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, Shutdown, SocketFlags, SocketType,
};
use std::{
    fs::File,
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    process::{Child, Command, Stdio},
    time::Duration,
};

const WORKER: &str = "store::witness_sync::process::member_sync_process_worker";
const PACKET_LEN: usize = 37;
const READY: u8 = 0x81;
const RELEASE: u8 = 0x82;
const DONE: u8 = 0x83;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Mode {
    Sync = 1,
    IoError = 2,
    Stale = 3,
    Disconnect = 4,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn send(peer: BorrowedFd<'_>, packet: &[u8; PACKET_LEN], file: Option<&File>) -> io::Result<()> {
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut aux = SendAncillaryBuffer::new(&mut control);
    let rights = file.map(|file| [file.as_fd()]);
    if let Some(ref rights) = rights {
        if !aux.push(SendAncillaryMessage::ScmRights(rights)) {
            return Err(invalid("member descriptor did not fit"));
        }
    }
    let n = sendmsg(peer, &[IoSlice::new(packet)], &mut aux, SendFlags::NOSIGNAL)?;
    if n != PACKET_LEN {
        return Err(invalid("short member sync packet"));
    }
    Ok(())
}

fn receive(
    peer: BorrowedFd<'_>,
    want_member: bool,
) -> io::Result<([u8; PACKET_LEN], Option<File>)> {
    let mut packet = [0u8; PACKET_LEN];
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut aux = RecvAncillaryBuffer::new(&mut control);
    let msg = recvmsg(
        peer,
        &mut [IoSliceMut::new(&mut packet)],
        &mut aux,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg.bytes == 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    if msg.bytes != PACKET_LEN
        || msg
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(invalid("incomplete member sync packet"));
    }
    let mut member = None;
    for message in aux.drain() {
        let RecvAncillaryMessage::ScmRights(fds) = message else {
            return Err(invalid("unexpected member sync ancillary data"));
        };
        for fd in fds {
            if !want_member || member.is_some() {
                return Err(invalid("unexpected descriptor in member sync packet"));
            }
            member = Some(File::from(fd));
        }
    }
    if want_member != member.is_some() {
        return Err(invalid("member sync requires exactly one descriptor"));
    }
    Ok((packet, member))
}

fn member_id(member: &File) -> io::Result<[u8; 16]> {
    identity(&member.metadata()?)
}

fn identity(stat: &std::fs::Metadata) -> io::Result<[u8; 16]> {
    if !stat.is_file() {
        return Err(invalid("sync probe requires a disposable regular member"));
    }
    let mut id = [0; 16];
    id[..8].copy_from_slice(&stat.dev().to_le_bytes());
    id[8..].copy_from_slice(&stat.ino().to_le_bytes());
    Ok(id)
}

pub(crate) struct Worker {
    channel: OwnedFd,
    child: Child,
}

impl Worker {
    pub(crate) fn spawn() -> io::Result<Self> {
        let (channel, worker) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        let deadline = Some(Duration::from_secs(8));
        for fd in [&channel, &worker] {
            set_socket_timeout(fd, Timeout::Recv, deadline)?;
            set_socket_timeout(fd, Timeout::Send, deadline)?;
        }
        let child = Command::new(std::env::current_exe()?)
            .args(["--ignored", "--exact", WORKER])
            .env("TIDEFS_WITNESS_CHILD", "1")
            .stdin(Stdio::from(worker))
            .stdout(Stdio::null())
            .spawn()?;
        Ok(Self { channel, child })
    }

    pub(crate) fn issue(
        &mut self,
        member: &File,
        mode: Mode,
        while_held: impl FnOnce(),
    ) -> io::Result<()> {
        // Linux permits fdatasync on a read-only regular descriptor. Reopen
        // only through the already admitted handle, then check exact identity.
        let read_only = File::open(format!("/proc/self/fd/{}", member.as_raw_fd()))?;
        let id = member_id(member)?;
        if member_id(&read_only)? != id {
            return Err(invalid("retained sync descriptor changed identity"));
        }
        let channel = self.channel.as_fd();
        let mut packet = [0; PACKET_LEN];
        packet[0] = mode as u8;
        packet[1..17].copy_from_slice(&rand::random::<[u8; 16]>());
        packet[17..33].copy_from_slice(&id);
        send(channel, &packet, Some(&read_only))?;
        drop(read_only);
        packet[0] = READY;
        if receive(channel, false)?.0 != packet {
            return Err(invalid(
                "worker readiness does not match member sync attempt",
            ));
        }
        while_held();
        if !matches!(mode, Mode::Disconnect) {
            packet[0] = RELEASE;
            send(channel, &packet, None)?;
        }
        let (completion, _) = receive(channel, false)?;
        packet[0] = DONE;
        if completion[..33] != packet[..33] {
            return Err(invalid(
                "worker completion does not match member sync attempt",
            ));
        }
        let errno = i32::from_le_bytes(completion[33..].try_into().unwrap());
        if errno < 0 {
            return Err(invalid("invalid sync status"));
        }
        if !self.child.wait()?.success() {
            return Err(io::Error::other("sync worker failed before terminal exit"));
        }
        if errno == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(errno))
        }
    }

    pub(crate) fn retains(&mut self, member: &File) -> io::Result<bool> {
        if self.child.try_wait()?.is_some() {
            return Ok(false);
        }
        let expected = member_id(member)?;
        let fds = std::fs::read_dir(format!("/proc/{}/fd", self.child.id()))?;
        for entry in fds {
            let path = entry?.path();
            // Inspect the retained descriptor via procfs without opening
            // arbitrary worker descriptors as files in the proprietor.
            if std::fs::metadata(path)
                .is_ok_and(|stat| identity(&stat).is_ok_and(|id| id == expected))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn reap(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
            self.child.wait()?;
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.reap();
    }
}

#[test]
#[ignore = "exec entry point for the private descriptor handoff probe"]
fn member_sync_process_worker() -> io::Result<()> {
    assert_eq!(std::env::var("TIDEFS_WITNESS_CHILD").as_deref(), Ok("1"));
    let input = io::stdin();
    let channel = input.as_fd();
    let (mut packet, member) = receive(channel, true)?;
    let member = member.expect("receive enforces one member descriptor");
    let mode = packet[0];
    if packet[17..33] != member_id(&member)? || packet[33..] != [0; 4] {
        return Err(invalid("worker received a different member"));
    }
    let flags = rustix::fs::fcntl_getfl(&member)?;
    if flags.intersection(rustix::fs::OFlags::ACCMODE) != rustix::fs::OFlags::RDONLY {
        return Err(invalid("worker must not receive writable member access"));
    }
    packet[0] = READY;
    send(channel, &packet, None)?;
    if mode == Mode::Disconnect as u8 {
        shutdown(channel, Shutdown::Write)?;
        // The socket has no more output. Hold the member until explicit
        // teardown; EOF alone does not say that the worker exited.
        let _ = receive(channel, false);
        drop(member);
        return Ok(());
    }
    packet[0] = RELEASE;
    if receive(channel, false)?.0 != packet {
        return Err(invalid("release does not match admitted sync"));
    }
    let result = if mode == Mode::IoError as u8 {
        Err(rustix::io::Errno::IO)
    } else if [Mode::Sync as u8, Mode::Stale as u8].contains(&mode) {
        rustix::fs::fdatasync(&member)
    } else {
        return Err(invalid("unknown witness operation"));
    };
    drop(member);
    packet[0] = DONE;
    if mode == Mode::Stale as u8 {
        packet[1] ^= 1;
    }
    packet[33..].copy_from_slice(&result.err().map_or(0, |e| e.raw_os_error()).to_le_bytes());
    send(channel, &packet, None)
}
