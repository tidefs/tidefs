// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable Linux service for bounded singleton member sync, not a publisher.
use super::{SharedCheckpointSync, SharedCheckpointSyncResult};
use rustix::net::{
    accept_with, bind, connect, listen, recvmsg, sendmsg, socket_with, AddressFamily,
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType,
};
use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};

const GRANT: u8 = 1;
const BUSY: u8 = 2;
const REQUEST: usize = 33;
const RESPONSE: usize = 37;
pub(super) const WORKERS: usize = 2;

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn socket() -> io::Result<OwnedFd> {
    Ok(socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )?)
}

pub(super) fn send(
    peer: BorrowedFd<'_>,
    packet: &[u8],
    rights: &[BorrowedFd<'_>],
) -> io::Result<()> {
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut aux = SendAncillaryBuffer::new(&mut control);
    if !rights.is_empty() && !aux.push(SendAncillaryMessage::ScmRights(rights)) {
        return Err(invalid("member and custody descriptors did not fit"));
    }
    let size = sendmsg(
        peer,
        &[IoSlice::new(packet)],
        &mut aux,
        SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
    )?;
    if size != packet.len() {
        return Err(invalid("short member sync packet"));
    }
    Ok(())
}

pub(super) fn receive<const N: usize>(
    peer: BorrowedFd<'_>,
    count: usize,
    flags: RecvFlags,
) -> io::Result<([u8; N], Vec<OwnedFd>)> {
    let (packet, descriptors) = receive_packet(peer, flags)?;
    if descriptors.len() != count {
        return Err(invalid("wrong number of sync descriptors"));
    }
    Ok((packet, descriptors))
}

pub(super) fn receive_packet<const N: usize>(
    peer: BorrowedFd<'_>,
    flags: RecvFlags,
) -> io::Result<([u8; N], Vec<OwnedFd>)> {
    let mut packet = [0; N];
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut aux = RecvAncillaryBuffer::new(&mut control);
    let msg = recvmsg(
        peer,
        &mut [IoSliceMut::new(&mut packet)],
        &mut aux,
        flags | RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg.bytes == 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    if msg.bytes != N
        || msg
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(invalid("incomplete member sync packet"));
    }
    let mut descriptors = Vec::new();
    for message in aux.drain() {
        let RecvAncillaryMessage::ScmRights(fds) = message else {
            return Err(invalid("unexpected ancillary message"));
        };
        descriptors.extend(fds);
    }
    Ok((packet, descriptors))
}

pub(super) fn member_id(member: &File) -> io::Result<[u8; 16]> {
    let stat = member.metadata()?;
    if !stat.is_file() {
        return Err(invalid("probe requires a regular member"));
    }
    let mut id = [0; 16];
    id[..8].copy_from_slice(&stat.dev().to_le_bytes());
    id[8..].copy_from_slice(&stat.ino().to_le_bytes());
    Ok(id)
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum ProbeBarrier {
    Sync = 0,
    Hold = 1,
    HoldAfterReplyLoss = 2,
}

/// A request for capacity, not a reservation. The receiver can poll it
/// without blocking or pinning a Pool generation before the grant arrives.
pub struct PendingReservation(OwnedFd);

impl PendingReservation {
    pub fn connect(path: &Path) -> io::Result<Self> {
        let peer = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )?;
        connect(&peer, &SocketAddrUnix::new(path)?)?;
        Ok(Self(peer))
    }

    pub fn completion_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }

    pub fn collect(self) -> io::Result<Option<Reservation>> {
        Reservation::collect(self.0, RecvFlags::DONTWAIT)
    }
}

/// One reserved service slot. The experiment reserves it off dispatch so
/// a saturated service cannot first stage a Pool checkpoint.
pub struct Reservation(pub(super) OwnedFd);

impl Reservation {
    pub fn reserve(path: &Path) -> io::Result<Option<Self>> {
        let peer = socket()?;
        connect(&peer, &SocketAddrUnix::new(path)?)?;
        Self::collect(peer, RecvFlags::empty())
    }

    fn collect(peer: OwnedFd, flags: RecvFlags) -> io::Result<Option<Self>> {
        match receive::<1>(peer.as_fd(), 0, flags)?.0[0] {
            GRANT => Ok(Some(Self(peer))),
            BUSY => Ok(None),
            _ => Err(invalid("unexpected service admission")),
        }
    }

    pub fn submit(self, job: SharedCheckpointSync, barrier: ProbeBarrier) -> io::Result<InFlight> {
        let identity = member_id(&job.member)?;
        let member = File::open(format!("/proc/self/fd/{}", job.member.as_raw_fd()))?;
        if member_id(&member)? != identity {
            return Err(invalid("descriptor was reopened on a different member"));
        }
        let (custody, lease) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        let mut request = [0; REQUEST];
        request[0] = barrier as u8;
        request[1..17].copy_from_slice(&rand::random::<[u8; 16]>());
        request[17..].copy_from_slice(&identity);
        send(self.0.as_fd(), &request, &[member.as_fd(), lease.as_fd()])?;
        Ok(InFlight {
            peer: self.0,
            request,
            custody: File::from(custody),
            attempt: job.attempt,
        })
    }
}

/// Transport outcome and descriptor lifetime use separate kernel objects.
/// Keep the Pool admitted even if the outcome socket fails.
pub struct InFlight {
    peer: OwnedFd,
    request: [u8; REQUEST],
    custody: File,
    attempt: Arc<()>,
}

impl InFlight {
    pub fn completion_fd(&self) -> BorrowedFd<'_> {
        self.peer.as_fd()
    }

    pub fn collect(&mut self) -> io::Result<SharedCheckpointSyncResult> {
        let (result, _) = receive::<RESPONSE>(self.peer.as_fd(), 0, RecvFlags::DONTWAIT)?;
        if result[..REQUEST] != self.request {
            return Err(invalid("completion names a different request or member"));
        }
        let errno = i32::from_le_bytes(result[REQUEST..].try_into().unwrap());
        if errno < 0 {
            return Err(invalid("invalid sync status"));
        }
        // Socket bytes have no custody authority. The trusted worker closes
        // the member then the write end before it sends its terminal result.
        let flags = rustix::fs::fcntl_getfl(&self.custody)?;
        rustix::fs::fcntl_setfl(&self.custody, flags | rustix::fs::OFlags::NONBLOCK)?;
        let observed = self.wait_terminal();
        rustix::fs::fcntl_setfl(&self.custody, flags)?;
        observed?;
        let result = if errno == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(errno))
        };
        Ok(SharedCheckpointSyncResult {
            attempt: Arc::clone(&self.attempt),
            result,
        })
    }

    pub fn wait_terminal(&mut self) -> io::Result<()> {
        loop {
            match self.custody.read(&mut [0]) {
                Ok(0) => return Ok(()),
                Ok(_) => return Err(invalid("unexpected custody signal bytes")),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

pub(super) struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn run(peer: OwnedFd, slot: Slot, held_job: &impl Fn() -> io::Result<()>) -> io::Result<()> {
    let (request, mut descriptors) = receive::<REQUEST>(peer.as_fd(), 2, RecvFlags::empty())?;
    // Unwind drops the member before the custody pipe. No path is sent to
    // this worker. The only job it can execute is sync of the received fd.
    let lease = descriptors.pop().unwrap();
    let member = File::from(descriptors.pop().unwrap());
    let flags = rustix::fs::fcntl_getfl(&member)?;
    if request[17..] != member_id(&member)?
        || flags.intersection(rustix::fs::OFlags::ACCMODE) != rustix::fs::OFlags::RDONLY
    {
        return Err(invalid("service rejected descriptor identity or access"));
    }
    match request[0] {
        0 => {}
        1 => held_job()?,
        2 => {
            rustix::net::shutdown(&peer, rustix::net::Shutdown::Write)?;
            held_job()?;
        }
        _ => return Err(invalid("unknown probe mode")),
    }
    let errno = rustix::fs::fdatasync(&member)
        .err()
        .map_or(0, |error| error.raw_os_error());
    drop(member);
    drop(lease);
    drop(slot);
    if request[0] == ProbeBarrier::HoldAfterReplyLoss as u8 {
        return Ok(());
    }
    let mut result = [0; RESPONSE];
    result[..REQUEST].copy_from_slice(&request);
    result[REQUEST..].copy_from_slice(&errno.to_le_bytes());
    send(peer.as_fd(), &result, &[])
}

/// Bind only within the private test directory. Two fixed workers service
/// all clients; admission counts reservations plus executing work together.
/// `clients` bounds this finite QA service, not simultaneous work.
pub fn serve(
    path: &Path,
    clients: usize,
    held_job: impl Fn() -> io::Result<()> + Sync,
) -> io::Result<()> {
    serve_bounded(path, clients, |peer, slot| run(peer, slot, &held_job))
}

pub(super) fn serve_bounded(
    path: &Path,
    clients: usize,
    execute: impl Fn(OwnedFd, Slot) -> io::Result<()> + Sync,
) -> io::Result<()> {
    let listener = socket()?;
    bind(&listener, &SocketAddrUnix::new(path)?)?;
    listen(&listener, 8)?;
    let held = Arc::new(AtomicUsize::new(0));
    let (jobs, ready) = mpsc::sync_channel::<(OwnedFd, Slot)>(WORKERS);
    let ready = Mutex::new(ready);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            let (ready, execute) = (&ready, &execute);
            scope.spawn(move || loop {
                let next = ready.lock().unwrap().recv();
                let Ok((peer, slot)) = next else {
                    break;
                };
                if let Err(error) = execute(peer, slot) {
                    eprintln!("shared service probe worker: {error}");
                }
            });
        }
        let result = (|| {
            for _ in 0..clients {
                let peer = accept_with(&listener, SocketFlags::CLOEXEC)?;
                if held
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                        (n < WORKERS).then_some(n + 1)
                    })
                    .is_err()
                {
                    send(peer.as_fd(), &[BUSY], &[])?;
                    continue;
                }
                let slot = Slot(Arc::clone(&held));
                send(peer.as_fd(), &[GRANT], &[])?;
                jobs.try_send((peer, slot))
                    .map_err(|_| invalid("reserved slot did not fit the service queue"))?;
            }
            Ok(())
        })();
        drop(jobs);
        result
    })
}
