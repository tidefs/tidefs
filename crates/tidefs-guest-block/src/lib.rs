// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Synchronous local backend for a single modern split-ring virtio-blk device.
#![forbid(unsafe_code)]
#![cfg(all(target_os = "linux", target_endian = "little"))]
mod setup;
#[cfg(test)]
mod stop_tests;
mod wire;
use rustix::event::{poll, PollFd, PollFlags};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{
        fs::MetadataExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
};
use tidefs_guest_ring::with_mapping;
use tidefs_guest_volume::{ReadOnlyExport, StableExport};
use tidefs_local_member::{DatasetId, MemberIdentity, RootExpectation};
type Result<T> = io::Result<T>;
fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn require(ok: bool, s: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(bad(s))
    }
}
fn u32at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn u64at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
const FLUSH: u64 = 1 << 9;
const SIZE_MAX: u64 = 1 << 1;
const SEG_MAX: u64 = 1 << 2;
// Both transfer limits must be negotiated. SIZE_MAX is per segment, not per request.
const READ_ONLY: u64 = 1 << 5;
const REQUIRED: u64 = SIZE_MAX | SEG_MAX | READ_ONLY | (1 << 30) | (1 << 32);
const FEATURES: u64 = REQUIRED | (1 << 6) | FLUSH;
const CONFIG: u64 = 1 << 9;
/// The VMM and operator must control the socket directory and its ancestors.
/// Bind only a fresh name, never remove an existing endpoint on startup.
/// PC/device reset is distinct from socket reconnect: disconnect ends the export.
pub fn serve_readonly(
    socket: &Path,
    member: &Path,
    id: MemberIdentity,
    dataset: DatasetId,
    expectation: impl Into<RootExpectation>,
) -> Result<()> {
    serve_readonly_with_pack(socket, member, id, dataset, expectation.into(), None)
}
pub fn serve_readonly_with_pack(
    socket: &Path,
    member: &Path,
    id: MemberIdentity,
    dataset: DatasetId,
    expectation: RootExpectation,
    pack: Option<&Path>,
) -> Result<()> {
    private_dir(socket)?;
    use tidefs_local_member::MemberReader;
    let reader = match pack {
        Some(dir) => MemberReader::open_with_authoritative_pack(member, id, dir),
        None => MemberReader::open(member, id),
    }
    .map_err(io::Error::other)?;
    let disk = ReadOnlyExport::from_member(reader, dataset, expectation, false)
        .map_err(io::Error::other)?;
    let listener = UnixListener::bind(socket)?;
    let _cleanup = Cleanup(socket);
    accept(listener, Disk::Pinned(disk))
}
/// Reserve a fresh name only after storage admission, before takeover can modify the member.
pub fn serve_writable(
    socket: &Path,
    member: &Path,
    id: MemberIdentity,
    dataset: DatasetId,
    floor: u64,
    digest: [u8; 32],
) -> Result<()> {
    serve_writable_with_pack(socket, member, id, dataset, floor, digest, None)
}
pub fn serve_writable_with_pack(
    socket: &Path,
    member: &Path,
    id: MemberIdentity,
    dataset: DatasetId,
    floor: u64,
    digest: [u8; 32],
    pack: Option<&Path>,
) -> Result<()> {
    serve_writer(socket, || {
        StableExport::open_reserved_with_pack(member, id, dataset, floor, digest, pack, || {
            reserve_socket(socket)
        })
    })
}
/// Serve stable writes through a private file port using the same single-peer
/// protocol and socket admission as the software writer. No board is selected.
pub fn serve_writable_with_file_port(
    socket: &Path,
    member: &Path,
    id: MemberIdentity,
    dataset: DatasetId,
    root: tidefs_local_member::RootStamp,
    port: Box<dyn tidefs_local_member::FileJoinPort>,
) -> Result<()> {
    serve_writer(socket, || {
        StableExport::open_reserved_with_file_port(member, id, dataset, root, port, || {
            reserve_socket(socket)
        })
    })
}
type SocketReservation<'a> = (UnixListener, Cleanup<'a>);
fn reserve_socket(socket: &Path) -> Result<SocketReservation<'_>> {
    Ok((UnixListener::bind(socket)?, Cleanup(socket)))
}
fn serve_writer<'a>(
    socket: &'a Path,
    open: impl FnOnce() -> std::result::Result<
        (StableExport, SocketReservation<'a>),
        tidefs_local_member::Error,
    >,
) -> Result<()> {
    private_dir(socket)?;
    let (disk, (listener, _cleanup)) = open().map_err(|error| match error {
        tidefs_local_member::Error::Io(e) => e,
        other => io::Error::other(other),
    })?;
    accept(listener, Disk::Writer(disk))
}
struct Cleanup<'a>(&'a Path);
impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}
fn private_dir(socket: &Path) -> Result<()> {
    let parent = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| bad("socket requires private directory"))?;
    let m = fs::symlink_metadata(parent)?;
    require(
        m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o077 == 0,
        "socket directory must be private and owned by the serving uid",
    )
}
enum Disk {
    Pinned(ReadOnlyExport),
    Writer(StableExport),
}
impl Disk {
    fn sectors(&self) -> u64 {
        match self {
            Self::Pinned(d) => d.sectors(),
            Self::Writer(d) => d.sectors(),
        }
    }
    fn negotiate_flush(&mut self, enabled: bool) {
        match self {
            Self::Pinned(d) => d.negotiate_flush(enabled),
            Self::Writer(d) => d.negotiate_flush(enabled),
        }
    }
    fn serve_one(&mut self, ring: &mut tidefs_guest_ring::Binding<'_>) -> Result<bool> {
        match self {
            Self::Pinned(d) => d.serve_one(ring),
            Self::Writer(d) => d.serve_one(ring),
        }
    }
}
fn accept(listener: UnixListener, disk: Disk) -> Result<()> {
    let (stream, _) = listener.accept()?;
    drop(listener);
    require(
        rustix::net::sockopt::socket_peercred(&stream)?.uid == rustix::process::geteuid(),
        "untrusted socket peer",
    )?;
    run(stream, disk)
}
fn send(sock: &mut UnixStream, code: u32, b: &[u8]) -> Result<()> {
    sock.write_all(
        &[
            code.to_le_bytes(),
            5u32.to_le_bytes(),
            (b.len() as u32).to_le_bytes(),
        ]
        .concat(),
    )?;
    sock.write_all(b)
}
fn send_base(sock: &mut UnixStream, cursor: u16) -> Result<()> {
    send(
        sock,
        11,
        &[0u32.to_le_bytes(), u32::from(cursor).to_le_bytes()].concat(),
    )
}
fn stop_reply(
    stop: impl FnOnce() -> Result<u16>,
    reply: impl FnOnce(u16) -> Result<()>,
) -> Result<()> {
    include!("stop-rule.inc")
}
fn run(mut socket: UnixStream, mut disk: Disk) -> Result<()> {
    let mut s = setup::Setup::new(matches!(disk, Disk::Writer(_)));
    loop {
        if !s.ready() {
            let Some(m) = wire::Message::receive(&mut socket)? else {
                return Ok(());
            };
            s.apply(&mut socket, m, disk.sectors())?;
            continue;
        }
        let (map, layout, gpa, base) = s.binding()?;
        disk.negotiate_flush(s.features & FLUSH != 0);
        let ended = with_mapping(map, layout, gpa, base, |mut ring| -> Result<bool> {
            // Start checks for existing work; a frontend need not inject a kick.
            let mut work = true;
            loop {
                let mut fds = vec![PollFd::new(&socket, PollFlags::IN)];
                if s.enabled {
                    fds.push(PollFd::new(
                        s.kick.as_ref().ok_or_else(|| bad("missing kick"))?,
                        PollFlags::IN,
                    ));
                }
                let zero = rustix::time::Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                match poll(&mut fds, if work && s.enabled { Some(&zero) } else { None }) {
                    Err(rustix::io::Errno::INTR) => continue,
                    r => r?,
                };
                if !fds[0].revents().is_empty() {
                    let Some(m) = wire::Message::receive(&mut socket)? else {
                        return Ok(true);
                    };
                    match m.code {
                        11 => {
                            require(m.files.is_empty() && m.body == [0; 8], "stop request")?;
                            stop_reply(
                                || {
                                    // The binding owns the consumed cursor, even when paused.
                                    let cursor = ring.stop()?;
                                    s.reset_queue();
                                    Ok(cursor)
                                },
                                |cursor| send_base(&mut socket, cursor),
                            )?;
                            return Ok(false);
                        }
                        18 => {
                            require(m.files.is_empty(), "enable fds")?;
                            s.set_enabled(&m.body)?;
                            work = s.enabled;
                        }
                        1 | 15 | 17 | 24 => s.apply(&mut socket, m, disk.sectors())?,
                        _ => return Err(bad("live reconfiguration unsupported")),
                    }
                    continue;
                }
                if s.enabled
                    && fds[1]
                        .revents()
                        .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
                {
                    return Err(bad("kick disconnected"));
                }
                if s.enabled && fds[1].revents().contains(PollFlags::IN) {
                    let mut tick = [0; 8];
                    s.kick.as_mut().unwrap().read_exact(&mut tick)?;
                    work = true;
                }
                if work && s.enabled {
                    let mut count = 0;
                    while count < usize::from(s.n.unwrap()) && disk.serve_one(&mut ring)? {
                        count += 1;
                    }
                    if count > 0 {
                        s.call
                            .as_mut()
                            .ok_or_else(|| bad("missing call"))?
                            .write_all(&1u64.to_ne_bytes())?;
                    }
                    work = count == usize::from(s.n.unwrap());
                }
            }
        })??;
        if ended {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_stop_writes_no_control_reply() {
        let (mut socket, mut peer) = UnixStream::pair().unwrap();
        let result = stop_reply(
            || Err(bad("injected uncertain completion")),
            |idx| send_base(&mut socket, idx),
        );
        assert!(result.is_err());
        drop(socket);
        let mut b = Vec::new();
        peer.read_to_end(&mut b).unwrap();
        assert!(b.is_empty());
    }
    #[test]
    fn setup_with_no_kick_or_call_cannot_start() {
        use std::{fs::File, io::Write};
        let mut disk = tempfile::tempfile().unwrap();
        disk.write_all(&[0; 4096]).unwrap();
        let (mut socket, _peer) = UnixStream::pair().unwrap();
        let mut s = setup::Setup::default();
        let mut apply = |s: &mut setup::Setup, code, body: Vec<u8>, files: Vec<File>| {
            s.apply(&mut socket, wire::Message { code, body, files }, 131072)
                .unwrap()
        };
        apply(&mut s, 3, vec![], vec![]);
        apply(&mut s, 2, FEATURES.to_le_bytes().to_vec(), vec![]);
        apply(&mut s, 16, CONFIG.to_le_bytes().to_vec(), vec![]);
        let region = [1u64, 0, 4096, 0, 0]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect();
        apply(&mut s, 5, region, vec![disk]);
        let st = |x: u32| [0u32.to_le_bytes(), x.to_le_bytes()].concat();
        apply(&mut s, 8, st(4), vec![]);
        apply(
            &mut s,
            9,
            [0u64, 0, 512, 256, 0]
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect(),
            vec![],
        );
        apply(&mut s, 10, st(0), vec![]);
        apply(&mut s, 18, st(1), vec![]);
        for code in [12, 13] {
            apply(&mut s, code, 256u64.to_le_bytes().to_vec(), vec![]);
            assert!(!s.ready());
        }
        for code in [12, 13] {
            apply(
                &mut s,
                code,
                0u64.to_le_bytes().to_vec(),
                vec![tempfile::tempfile().unwrap()],
            );
            assert_eq!(s.ready(), code == 13);
        }
        assert!(s.binding().is_ok());
        for missing in [SIZE_MAX, SEG_MAX, SIZE_MAX | SEG_MAX] {
            apply(
                &mut s,
                2,
                (FEATURES & !missing).to_le_bytes().to_vec(),
                vec![],
            );
            assert!(!s.ready());
            assert!(s.binding().is_err());
        }
        apply(&mut s, 2, FEATURES.to_le_bytes().to_vec(), vec![]);
        s.reset_queue();
        assert!(!s.ready());
        assert!(s.binding().is_err());
    }
}
