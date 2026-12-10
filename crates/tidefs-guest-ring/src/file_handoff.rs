// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::{invalid, FileRamWindow};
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
    fs::File,
    io::{self, IoSliceMut},
    mem::MaybeUninit,
    os::{fd::AsFd, unix::net::UnixStream},
};
/// Receives one datagram from the supervisor, never from the vhost frontend.
pub fn receive_file_handoff(
    input: impl AsFd,
    pid: i32,
    window: FileRamWindow,
) -> io::Result<(UnixStream, File)> {
    include!("bin/virtiofs-worker/worker-channel.inc");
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
    include!("bin/virtiofs-worker/worker-packet.inc");
    let mut fds = Vec::new();
    for c in aux.drain() {
        match c {
            RecvAncillaryMessage::ScmRights(rights) => fds.extend(rights),
            _ => return Err(invalid("unexpected handoff ancillary data")),
        }
    }
    include!("bin/virtiofs-worker/worker-rights.inc");
    let [peer, ram] = fds
        .try_into()
        .map_err(|_| invalid("expected two descriptors"))?;
    let peer = UnixStream::from(peer);
    let ram = File::from(ram);
    include!("bin/virtiofs-worker/worker-peer.inc");
    include!("bin/virtiofs-worker/worker-identity.inc");
    let sealed = fcntl_get_seals(&ram)?.contains(SealFlags::GROW | SealFlags::SHRINK);
    let meta = ram.metadata()?;
    include!("bin/virtiofs-worker/worker-ram.inc");
    Ok((peer, ram))
}
