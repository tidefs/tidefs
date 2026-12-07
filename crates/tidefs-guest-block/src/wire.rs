// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
use std::{fs::File, io::IoSliceMut, mem::MaybeUninit};

pub(super) struct Message {
    pub(super) code: u32,
    pub(super) body: Vec<u8>,
    pub(super) files: Vec<File>,
}
impl Message {
    pub fn receive(sock: &mut UnixStream) -> Result<Option<Self>> {
        let mut header = [0; 12];
        let mut aux = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(8))];
        let mut c = RecvAncillaryBuffer::new(&mut aux);
        let rx = recvmsg(
            &*sock,
            &mut [IoSliceMut::new(&mut header)],
            &mut c,
            RecvFlags::CMSG_CLOEXEC,
        )?;
        if rx.bytes == 0 {
            return Ok(None);
        }
        require(
            !rx.flags
                .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC),
            "truncated control",
        )?;
        let mut files = Vec::new();
        for msg in c.drain() {
            match msg {
                RecvAncillaryMessage::ScmRights(fds) => files.extend(fds.map(File::from)),
                _ => return Err(bad("unexpected ancillary data")),
            }
        }
        sock.read_exact(&mut header[rx.bytes..])?;
        let (code, flags, len) = (
            u32at(&header, 0),
            u32at(&header, 4),
            u32at(&header, 8) as usize,
        );
        require(flags == 1 && len <= 512, "unsupported vhost header")?;
        let mut body = vec![0; len];
        sock.read_exact(&mut body)?;
        Ok(Some(Self { code, body, files }))
    }
}
