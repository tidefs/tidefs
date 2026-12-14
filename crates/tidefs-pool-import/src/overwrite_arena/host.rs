// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One host listener per lane. A request delegates bounded data grains,
//! never control pages, the publisher, or the choice of placement.

mod credit;
mod io_grain;
mod service;
#[cfg(feature = "compact-arena-qa")]
pub(super) mod prepaid;
#[cfg(feature = "compact-arena-qa")]
mod timing;
#[cfg(feature = "compact-arena-qa")]
pub(super) use timing::now_if as write_trace_now;
#[cfg(feature = "compact-arena-qa")]
pub use credit::ProtectedWrite;

#[cfg(test)]
pub(super) fn serve_test_lane(directory: &Path, locks: &Path, stalled: [u8; 16], gate: &Path) -> io::Result<()> {
    service::serve_with(directory, locks, Lane::Write, 2, 1, |lane, ticket, member, body, bytes| {
        if ticket.first.identity.pool == stalled {
            File::create(gate.join("started"))?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while !gate.join("release").exists() {
                if std::time::Instant::now() >= deadline { return Err(io::Error::other("test transfer barrier timed out")); }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        io_grain::execute(lane, ticket, member, body, bytes)
    })
}

// Only the unit-test binary can serve the disposable compact stamp. The
// listener, peer/import check, credits and transfer path are the normal ones.
#[cfg(test)]
pub(super) fn serve_compact_test_lane(directory: &Path, locks: &Path, gate: &Path) -> io::Result<()> {
    service::serve_with(directory, locks, Lane::Write, 2, 1, |lane, work, member, body, bytes| {
        let member = io_grain::reopen_request(lane, member)?;
        let (_, geometry) = super::compact_qa::inspect_stamp(&member, work.first.identity)?;
        File::create(gate.join("started"))?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !gate.join("release").exists() {
            if std::time::Instant::now() >= deadline { return Err(io::Error::other("compact transfer barrier timed out")); }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        io_grain::transfer(lane, work, &member, geometry, body, bytes)
    })
}

#[cfg(feature = "compact-arena-qa")]
pub(super) fn serve_compact_lane(
    directory: &Path, locks: &Path, lane: Lane, workers: usize, cap: usize,
    gates: &[(Identity, u64, &Path)], writeback: Option<fn(&File, u64, u64)>,
    protected: Option<ProtectedWrite>,
) -> io::Result<()> {
    // Hold the namespace inode until serve_inner closes the listener and
    // joins its worker threads. A socket name can disappear before then.
    let _writer = if lane == Lane::Write {
        Some(claim_compact_write(directory)?)
    } else {
        None
    };
    let trace = if lane == Lane::Write { timing::Trace::open()? } else { None };
    let paired_read = lane == Lane::Write && std::env::var_os("TIDEFS_COMPACT_QA_PAIR_READ").is_some();
    let scratch_bytes = (1 + usize::from(paired_read)) * GRAIN_BYTES as usize;
    service::serve_inner(directory, locks, lane, workers, cap, scratch_bytes, protected, trace, |lane, work, member, body, bytes| {
        let member = io_grain::reopen_request(lane, member)?;
        let (_, geometry) = super::compact_qa::inspect_stamp(&member, work.first.identity)?;
        if let Some((_, _, gate)) = gates.iter().find(|(id, grain, _)| *id == work.first.identity && *grain == work.first.grain) {
            File::create(gate.join("started"))?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while !gate.join("release").exists() {
                if std::time::Instant::now() >= deadline { return Err(io::Error::other("compact lane gate timed out")); }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        io_grain::transfer(lane, work, &member, geometry, body, bytes)?;
        if let (Lane::Write, Some(start)) = (lane, writeback) {
            // transfer checked each destination and placed the entire job.
            let offset = |grain| geometry.data_offset(grain).expect("placed compact grain");
            let first = offset(work.first.grain);
            if let Some(second) = work.second {
                let second = offset(second.grain);
                if first.abs_diff(second) == GRAIN_BYTES {
                    start(&member, first.min(second), 2 * GRAIN_BYTES);
                } else {
                    start(&member, first, GRAIN_BYTES);
                    start(&member, second, GRAIN_BYTES);
                }
            } else {
                start(&member, first, GRAIN_BYTES);
            }
        }
        Ok(())
    })
}

#[cfg(feature = "compact-arena-qa")]
fn claim_compact_write(directory: &Path) -> io::Result<File> {
    use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};

    let dir = File::from(open(
        directory,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    check_private_directory(&dir.metadata()?)?;
    match flock(&dir, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(dir),
        Err(rustix::io::Errno::WOULDBLOCK) => Err(io::Error::other(
            "compact WRITE broker already owns this socket directory",
        )),
        Err(error) => Err(error.into()),
    }
}

pub use service::serve;
pub(super) use io_grain::{buffer, pair_buffer, read_only, read_result};

use rustix::net::{connect, recvmsg, sendmsg, socket_with, sockopt::socket_peercred, AddressFamily,
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType};
use std::{fs::File, io::{self, IoSlice, IoSliceMut}, mem::MaybeUninit,
    os::{fd::{AsFd, BorrowedFd, OwnedFd}, unix::fs::MetadataExt}, path::Path};
use tidefs_canonical_frame::overwrite_arena::Identity;
#[cfg(feature = "compact-arena-qa")]
use tidefs_canonical_frame::overwrite_arena::GRAIN_BYTES;

const REQUEST: usize = 112;
const RESPONSE: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lane { Read, Write }

impl Lane {
    fn name(self) -> &'static str { match self { Self::Read => "arena-read.sock", Self::Write => "arena-write.sock" } }
    fn tag(self) -> u8 { match self { Self::Read => 1, Self::Write => 2 } }
}

/// Supplied only by the owner after charging work and verifying the mapping.
#[derive(Clone, Copy)]
pub(super) struct Ticket {
    pub identity: Identity,
    pub serial: u64,
    pub birth: (u64, u64),
    pub grain: u64,
    pub digest: [u8; 32],
}

impl Ticket {
    fn encode(self, lane: Lane) -> [u8; REQUEST] {
        let mut bytes = [0; REQUEST];
        bytes[..8].copy_from_slice(b"TIDARWK1");
        bytes[8] = lane.tag();
        bytes[16..32].copy_from_slice(&self.identity.pool);
        bytes[32..48].copy_from_slice(&self.identity.member);
        bytes[48..56].copy_from_slice(&self.serial.to_le_bytes());
        bytes[56..64].copy_from_slice(&self.grain.to_le_bytes());
        bytes[64..72].copy_from_slice(&self.birth.0.to_le_bytes());
        bytes[72..80].copy_from_slice(&self.birth.1.to_le_bytes());
        bytes[80..].copy_from_slice(&self.digest);
        bytes
    }

    fn decode(lane: Lane, bytes: &[u8; REQUEST]) -> io::Result<Self> {
        if &bytes[..8] != b"TIDARWK1" || bytes[8] != lane.tag() || bytes[9..16] != [0; 7] {
            return Err(invalid("arena lane request header"));
        }
        let ticket = Self { identity: Identity {
            pool: bytes[16..32].try_into().unwrap(), member: bytes[32..48].try_into().unwrap(),
        }, serial: u64::from_le_bytes(bytes[48..56].try_into().unwrap()),
            grain: u64::from_le_bytes(bytes[56..64].try_into().unwrap()),
            birth: (u64::from_le_bytes(bytes[64..72].try_into().unwrap()),
                u64::from_le_bytes(bytes[72..80].try_into().unwrap())),
            digest: bytes[80..].try_into().unwrap(),
        };
        if ticket.identity.pool == [0; 16] || ticket.identity.member == [0; 16] || ticket.serial == 0 || ticket.birth.0 == 0 || ticket.birth.1 == 0 {
            return Err(invalid("arena lane request ticket"));
        }
        Ok(ticket)
    }
}

#[derive(Clone, Copy)]
struct Work { first: Ticket, second: Option<Ticket> }

impl Work {
    fn grains(self) -> usize { if self.second.is_some() { 2 } else { 1 } }

    fn pair(first: Ticket, second: Ticket) -> io::Result<Self> {
        if first.identity != second.identity || first.grain == second.grain
            || first.birth.0 != second.birth.0 || first.birth.1.checked_add(1) != Some(second.birth.1)
            || first.serial != first.birth.1 || second.serial != second.birth.1
        { return Err(invalid("arena pair requires two distinct adjacent births of one member")); }
        Ok(Self { first, second: Some(second) })
    }
}

pub enum Status { Done, Busy, Failed(io::Error) }

/// Sending a packet and polling its terminal outcome are separate actions.
/// EOF or a malformed reply is uncertain, not a terminal result.
#[must_use = "keep the grant until a terminal reply or a fenced reimport"]
pub struct Pending(OwnedFd);

impl Pending {
    pub fn readiness(&self) -> BorrowedFd<'_> { self.0.as_fd() }

    pub fn poll(&self) -> io::Result<Option<Status>> {
        let mut bytes = [0; RESPONSE];
        let msg = match recvmsg(&self.0, &mut [IoSliceMut::new(&mut bytes)], &mut RecvAncillaryBuffer::default(), RecvFlags::DONTWAIT) {
            Ok(msg) => msg,
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if msg.bytes != RESPONSE || msg.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC) || bytes[1..4] != [0; 3] {
            return Err(invalid("missing exact arena worker result"));
        }
        let errno = i32::from_le_bytes(bytes[4..].try_into().unwrap());
        Ok(Some(match (bytes[0], errno) {
            (1, 0) => Status::Done,
            (2, 0) => Status::Busy,
            (3, 1..=4095) => Status::Failed(io::Error::from_raw_os_error(errno)),
            _ => return Err(invalid("invalid arena worker result")),
        }))
    }
}

/// The kernel holds all three descriptors from packet submission until
/// receipt or socket destruction. The client also retains its original claim.
pub(super) fn submit(directory: &Path, lane: Lane, ticket: Ticket, member: &File, custody: &File, body: &File) -> io::Result<Pending> {
    send_work(directory, lane, Work { first: ticket, second: None }, member, custody, body)
}

pub(super) fn submit_pair(directory: &Path, [first, second]: [Ticket; 2], member: &File, custody: &File, body: &File) -> io::Result<Pending> {
    send_work(directory, Lane::Write, Work::pair(first, second)?, member, custody, body)
}

fn send_work(directory: &Path, lane: Lane, work: Work, member: &File, custody: &File, body: &File) -> io::Result<Pending> {
    send_connected(open_connection(directory, lane)?.0, lane, work, member, custody, body)
}

fn open_connection(directory: &Path, lane: Lane) -> io::Result<(OwnedFd, rustix::process::Pid)> {
    try_open_connection(directory, lane)?.ok_or_else(|| rustix::io::Errno::AGAIN.into())
}

fn try_open_connection(directory: &Path, lane: Lane) -> io::Result<Option<(OwnedFd, rustix::process::Pid)>> {
    private_directory(directory)?;
    let socket = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, flags(), None)?;
    match connect(&socket, &SocketAddrUnix::new(directory.join(lane.name()))?) {
        Ok(()) => {},
        // Linux nonblocking AF_UNIX: discard the unposted connection.
        Err(rustix::io::Errno::AGAIN) => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let peer = socket_peercred(&socket)?;
    if peer.uid.as_raw() != 0 { return Err(invalid("arena host endpoint is not root")); }
    Ok(Some((socket, peer.pid)))
}

#[cfg(feature = "compact-arena-qa")]
pub(super) fn submit_prepaid(socket: OwnedFd, first: Ticket, second: Option<Ticket>, member: &File, custody: &File, body: &File) -> io::Result<Pending> {
    let work = match second {
        Some(second) => Work::pair(first, second)?,
        None => Work { first, second: None },
    };
    send_connected(socket, Lane::Write, work, member, custody, body)
}

fn send_connected(socket: OwnedFd, lane: Lane, work: Work, member: &File, custody: &File, body: &File) -> io::Result<Pending> {
    let fds = [member.as_fd(), custody.as_fd(), body.as_fd()];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&fds)) { return Err(invalid("arena worker descriptors do not fit")); }
    let first = work.first.encode(lane);
    let second = work.second.map(|ticket| ticket.encode(lane));
    let slices = [IoSlice::new(&first), IoSlice::new(second.as_ref().map_or(&[], |part| part.as_slice()))];
    let sent = sendmsg(&socket, &slices[..work.grains()], &mut control, SendFlags::NOSIGNAL)?;
    if sent != REQUEST * work.grains() { return Err(invalid("arena worker packet was not sent atomically")); }
    Ok(Pending(socket))
}

enum Packet {
    Work(Work, [File; 3]),
    #[cfg(feature = "compact-arena-qa")]
    Register([u8; 16], File),
}

fn receive(socket: &OwnedFd, lane: Lane) -> io::Result<Packet> {
    let mut bytes = [0; 2 * REQUEST];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let msg = recvmsg(socket, &mut [IoSliceMut::new(&mut bytes)], &mut control, RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT)?;
    let fds: Vec<_> = control.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(fds) => Some(fds), _ => None,
    }).flatten().map(File::from).collect();
    if msg.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC) {
        return Err(invalid("incomplete arena worker packet"));
    }
    #[cfg(feature = "compact-arena-qa")]
    if lane == Lane::Write && msg.bytes == prepaid::REGISTER_BYTES && &bytes[..8] == prepaid::MAGIC {
        let pool = bytes[8..prepaid::REGISTER_BYTES].try_into().unwrap();
        let [record]: [File; 1] = fds.try_into().map_err(|_| invalid("expected one compact grant descriptor"))?;
        return Ok(Packet::Register(pool, record));
    }
    if !(msg.bytes == REQUEST || (lane == Lane::Write && msg.bytes == 2 * REQUEST)) {
        return Err(invalid("incomplete arena worker packet"));
    }
    let first = Ticket::decode(lane, bytes[..REQUEST].try_into().unwrap())?;
    let work = if msg.bytes == REQUEST { Work { first, second: None } } else {
        Work::pair(first, Ticket::decode(lane, bytes[REQUEST..].try_into().unwrap())?)?
    };
    Ok(Packet::Work(work, fds.try_into().map_err(|_| invalid("expected three arena descriptors"))?))
}

fn flags() -> SocketFlags { SocketFlags::CLOEXEC | SocketFlags::NONBLOCK }
fn invalid(reason: &'static str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, reason) }

fn private_directory(path: &Path) -> io::Result<()> {
    check_private_directory(&path.symlink_metadata()?)
}

fn check_private_directory(meta: &std::fs::Metadata) -> io::Result<()> {
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(invalid("arena worker directory must be private and root-owned"));
    }
    Ok(())
}
