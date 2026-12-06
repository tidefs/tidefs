// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rustix::{
    fs::{fcntl_get_seals, fcntl_getfl, OFlags, SealFlags},
    net::{
        recvmsg,
        sockopt::{socket_acceptconn, socket_domain, socket_peercred, socket_type},
        AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
        SocketType,
    },
};
use std::{
    env,
    ffi::OsStr,
    fs::File,
    io::{self, IoSliceMut},
    mem::MaybeUninit,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    time::Duration,
};
use tidefs_guest_ring::{
    serve_authorized_file_peer, serve_authorized_link_peer, serve_authorized_rename_peer,
    serve_authorized_resize_peer, serve_authorized_unlink_peer, serve_authorized_write_peer,
    FileExportConfig, FileQueueBases, FileRamWindow, GuestOpenAbi,
};
use tidefs_local_member::{DatasetId, MemberIdentity};
fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}
fn hex<const N: usize>(v: &OsStr) -> io::Result<[u8; N]> {
    let bytes = v.as_encoded_bytes();
    if bytes.len() != N * 2 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(invalid("invalid hex ID or digest"));
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(std::str::from_utf8(&bytes[i * 2..i * 2 + 2]).unwrap(), 16).unwrap();
    }
    Ok(out)
}
fn number<T: std::str::FromStr>(v: &OsStr) -> io::Result<T> {
    v.to_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| invalid("invalid decimal argument"))
}
const USAGE: &str = concat!(
    "expected: MEMBER_PATH POOL_ID MEMBER_ID DATASET_ID MIN_GENERATION ",
    "VMM_PID GUEST_UID GUEST_GID GPA LENGTH FILE_OFFSET MAX_NODES [--allow-unlink|--allow-rename|--allow-write|--allow-resize|--allow-link EXACT_ROOT_DIGEST]"
);
/// Receives one datagram from the supervisor, never from the vhost frontend.
fn handoff(input: impl AsFd, pid: i32, window: FileRamWindow) -> io::Result<(UnixStream, File)> {
    include!("worker-channel.inc");
    let mut tag = [0u8; 4];
    let mut buf = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut aux = RecvAncillaryBuffer::new(&mut buf);
    let msg = loop {
        match recvmsg(
            &input,
            &mut [IoSliceMut::new(&mut tag)],
            &mut aux,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Err(rustix::io::Errno::INTR) => continue,
            r => break r?,
        }
    };
    include!("worker-packet.inc");
    let mut fds = Vec::new();
    for c in aux.drain() {
        match c {
            RecvAncillaryMessage::ScmRights(rights) => fds.extend(rights),
            _ => return Err(invalid("unexpected handoff ancillary data")),
        }
    }
    include!("worker-rights.inc");
    let [peer, ram] = fds
        .try_into()
        .map_err(|_| invalid("expected two descriptors"))?;
    let peer = UnixStream::from(peer);
    let ram = File::from(ram);
    include!("worker-peer.inc");
    include!("worker-identity.inc");
    let sealed = fcntl_get_seals(&ram)?.contains(SealFlags::GROW | SealFlags::SHRINK);
    let meta = ram.metadata()?;
    include!("worker-ram.inc");
    Ok((peer, ram))
}
pub(super) fn run() -> io::Result<FileQueueBases> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    enum Edit {
        Unlink([u8; 32]),
        Rename([u8; 32]),
        Write([u8; 32]),
        Resize([u8; 32]),
        Link([u8; 32]),
    }
    let (args, edit) = match args.as_slice() {
        [args @ .., flag, d] if flag == "--allow-unlink" => (args, Some(Edit::Unlink(hex(d)?))),
        [args @ .., flag, d] if flag == "--allow-rename" => (args, Some(Edit::Rename(hex(d)?))),
        [args @ .., flag, d] if flag == "--allow-write" => (args, Some(Edit::Write(hex(d)?))),
        [args @ .., flag, d] if flag == "--allow-resize" => (args, Some(Edit::Resize(hex(d)?))),
        [args @ .., flag, d] if flag == "--allow-link" => (args, Some(Edit::Link(hex(d)?))),
        a => (a, None),
    };
    let [path, pool, member, dataset, minimum, pid, uid, gid, gpa, len, offset, nodes] = args
    else {
        return Err(invalid(USAGE));
    };
    let cfg = FileExportConfig {
        path: Path::new(path),
        member: MemberIdentity {
            pool: hex(pool)?,
            member: hex(member)?,
        },
        dataset: DatasetId(hex(dataset)?),
        minimum: number(minimum)?,
        guest_owner: (number(uid)?, number(gid)?),
        guest_open_abi: GuestOpenAbi::LinuxArm64,
        max_nodes: number(nodes)?,
    };
    let window = FileRamWindow {
        guest_base: number(gpa)?,
        len: number(len)?,
        file_offset: number(offset)?,
    };
    let (peer, ram) = handoff(io::stdin(), number(pid)?, window)?;
    peer.set_read_timeout(Some(Duration::from_secs(10)))?;
    peer.set_write_timeout(Some(Duration::from_secs(10)))?;
    let bases = match edit {
        Some(Edit::Rename(d)) => serve_authorized_rename_peer(peer, &ram, window, cfg, d),
        Some(Edit::Unlink(d)) => serve_authorized_unlink_peer(peer, &ram, window, cfg, d),
        Some(Edit::Write(d)) => serve_authorized_write_peer(peer, &ram, window, cfg, d),
        Some(Edit::Resize(d)) => serve_authorized_resize_peer(peer, &ram, window, cfg, d),
        Some(Edit::Link(d)) => serve_authorized_link_peer(peer, &ram, window, cfg, d),
        None => serve_authorized_file_peer(peer, &ram, window, cfg),
    }?;
    bases.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "peer disconnected before activation",
        )
    })
}
