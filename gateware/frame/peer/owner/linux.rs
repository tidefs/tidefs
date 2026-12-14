// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use tidefs_card_peer::{
    link::Link,
    named::{Geometry, Target},
    Grant, DISCARD, WRITE_ZEROES,
};
use tidefs_local_filesystem::RootAuthenticationKey;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    devices: Vec<PathBuf>,
    pool: [u8; 16],
    pool_name: String,
    name: String,
    dataset: [u8; 16],
    minimum_generation: u64,
    card: [u8; 6],
    owner: [u8; 6],
    attachment: u64,
    session: u64,
    #[serde(default)]
    recovery: bool,
    export: Export,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum Export {
    Volume { read_only: bool },
    Filesystem { uid: u32, gid: u32, read_only: bool },
}
fn selection(mut manager: &UnixStream) -> io::Result<(Selection, [u8; 32], [u8; 32])> {
    let mut size = [0; 4];
    manager.read_exact(&mut size)?;
    let len = u32::from_le_bytes(size) as usize;
    if !(1..=65536).contains(&len) {
        return Err(io::Error::other("invalid attachment length"));
    }
    let mut bytes = vec![0; len];
    manager.read_exact(&mut bytes)?;
    let selection: Selection = serde_json::from_slice(&bytes)
        .map_err(|_| io::Error::other("invalid attachment selection"))?;
    let mut key = [0; 32];
    manager.read_exact(&mut key)?;
    let mut root = [0; 32];
    if matches!(&selection.export, Export::Filesystem { .. }) {
        manager.read_exact(&mut root)?;
    }
    Ok((selection, key, root))
}

fn ready(
    mut manager: &UnixStream,
    selection: &Selection,
    key: [u8; 32],
    generation: u64,
    geometry: Option<Geometry>,
) -> io::Result<Grant> {
    let admitted = Grant::new(
        selection.card,
        selection.owner,
        selection.attachment,
        selection.session,
        generation,
        key,
    )?;
    let mut reply = [0; 37];
    reply[..8].copy_from_slice(&generation.to_le_bytes());
    if let Some(g) = geometry {
        reply[8..16].copy_from_slice(&(g.capacity / 512).to_le_bytes());
        reply[16..36].copy_from_slice(&g.serial);
        reply[36] = u8::from(g.read_only);
    }
    manager.write_all(&reply)?;
    Ok(admitted)
}

impl Selection {
    fn target<'a>(&'a self, metadata: &'a Path) -> Target<'a> {
        Target {
            devices: &self.devices,
            locks: Path::new("/run/tidefs/import"),
            metadata,
            pool: self.pool,
            pool_name: &self.pool_name,
            name: &self.name,
            dataset: self.dataset,
            minimum_generation: self.minimum_generation,
            confirm_root: None,
        }
    }

    fn metadata(&self) -> PathBuf {
        let id = self
            .pool
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        Path::new("/run/tidefs/pools").join(id)
    }
}

pub(super) fn run() -> io::Result<()> {
    let (ethernet, control) = (io::stdin(), io::stdout());
    let mut manager = UnixStream::from(control.as_fd().try_clone_to_owned()?);
    manager.peer_addr()?;
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (None, None) => (),
        (Some(mode), None) if mode == "--paired" => return paired(&manager, false),
        (Some(mode), None) if mode == "--paired-probe" => return paired(&manager, true),
        _ => return Err(io::Error::other("expected inherited ports only")),
    }
    let link = Link {
        ethernet: ethernet.as_fd(),
        manager: control.as_fd(),
    };
    let (s, key, root) = selection(&manager)?;
    Grant::new(
        s.card,
        s.owner,
        s.attachment,
        s.session,
        s.minimum_generation,
        key,
    )?;
    let confirm_root = |token: [u8; 40]| {
        let mut control = &manager;
        control.write_all(&token)?;
        let mut reply = [0; 40];
        control.read_exact(&mut reply)?;
        if token != reply {
            return Err(io::Error::other("recovery root not confirmed"));
        }
        Ok(())
    };
    let metadata = s.metadata();
    let mut target = s.target(&metadata);
    target.confirm_root = s.recovery.then_some(&confirm_root);
    // Count actual dispatches, not cached replies. Bound the report by
    // operation classes, independent of the lifetime of the attachment.
    let mut counts = [0u64; 5];
    let closed = match s.export {
        Export::Volume { read_only } => target.serve_volume(
            link,
            read_only,
            |geometry, generation| ready(&manager, &s, key, generation, Some(geometry)),
            |op, _, _| {
                counts[match op {
                    DISCARD => 3,
                    WRITE_ZEROES => 4,
                    _ => op as usize,
                }] += 1
            },
        )?,
        Export::Filesystem {
            uid,
            gid,
            read_only,
        } => target.serve_filesystem(
            link,
            RootAuthenticationKey::from_bytes32(root),
            (uid, gid),
            read_only,
            |generation| ready(&manager, &s, key, generation, None),
            |op, priority, success| {
                if priority {
                    counts[4] += 1;
                } else if success {
                    if let Some(index) = [16, 20, 30, 50].iter().position(|&n| op == n) {
                        counts[index] += 1;
                    }
                }
            },
        )?,
    };
    // This point is unreachable on EOF, failed drain, or failed export.
    manager.write_all(&closed.to_le_bytes())?;
    for count in counts {
        manager.write_all(&count.to_le_bytes())?;
    }
    Ok(())
}

fn paired(mut manager: &UnixStream, probe_only: bool) -> io::Result<()> {
    use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
    use std::{io::IoSliceMut, mem::MaybeUninit};
    let mut raw = [0];
    let mut ancillary = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut aux = RecvAncillaryBuffer::new(&mut ancillary);
    let packet = recvmsg(
        manager,
        &mut [IoSliceMut::new(&mut raw)],
        &mut aux,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let mut fds = Vec::new();
    for message in aux.drain() {
        match message {
            RecvAncillaryMessage::ScmRights(rights) => fds.extend(rights),
            _ => return Err(io::Error::other("unexpected paired descriptor data")),
        }
    }
    if packet.bytes != 1
        || raw != *b"P"
        || packet
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
    {
        return Err(io::Error::other("invalid paired descriptor message"));
    }
    let [disk_wire, file_wire, disk_drain, file_drain] = fds
        .try_into()
        .map_err(|_| io::Error::other("expected four paired descriptors"))?;
    let (block, block_key, _) = selection(manager)?;
    let (file, file_key, root) = selection(manager)?;
    let (
        Export::Volume {
            read_only: block_read_only,
        },
        Export::Filesystem {
            uid,
            gid,
            read_only: file_read_only,
        },
    ) = (&block.export, &file.export)
    else {
        return Err(io::Error::other("expected a block and file pair"));
    };
    if block.recovery != file.recovery
        || (probe_only && !file.recovery)
        || block.attachment == file.attachment
        || block_key == file_key
    {
        return Err(io::Error::other("invalid paired admission"));
    }
    let block_metadata = block.metadata();
    let file_metadata = file.metadata();
    let links = [
        Link {
            ethernet: disk_wire.as_fd(),
            manager: disk_drain.as_fd(),
        },
        Link {
            ethernet: file_wire.as_fd(),
            manager: file_drain.as_fd(),
        },
    ];
    let confirm_root = |token: [u8; 40]| {
        let mut channel = manager;
        channel.write_all(&token)?;
        if !probe_only {
            let mut approval = [0; 40];
            channel.read_exact(&mut approval)?;
            if approval != token {
                return Err(io::Error::other("paired recovery root not confirmed"));
            }
        }
        Ok(())
    };
    let mut file_target = file.target(&file_metadata);
    file_target.confirm_root = file.recovery.then_some(&confirm_root);
    let closed = block.target(&block_metadata).serve_pair(
        &file_target,
        links,
        RootAuthenticationKey::from_bytes32(root),
        (*uid, *gid),
        [*block_read_only, *file_read_only],
        probe_only,
        |geometry, generation| {
            Ok((
                ready(manager, &block, block_key, generation, Some(geometry))?,
                ready(manager, &file, file_key, generation, None)?,
            ))
        },
    )?;
    if probe_only {
        return Ok(());
    }
    manager.write_all(&closed.to_le_bytes())
}
