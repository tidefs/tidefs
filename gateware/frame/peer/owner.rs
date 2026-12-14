// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Internal worker for a single preselected, locally owned card attachment.
//! No operator commands. Inherit the frame port on stdin and a private
//! bidirectional control socket on stdout. All diagnostics go to stderr.
#![forbid(unsafe_code)]

#[cfg(not(all(target_os = "linux", target_endian = "little")))]
fn main() -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(all(target_os = "linux", target_endian = "little"))]
fn main() -> std::io::Result<()> {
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
    if std::env::args_os().len() != 1 {
        return Err(io::Error::other("expected inherited ports only"));
    }
    let (ethernet, control) = (io::stdin(), io::stdout());
    let mut manager = UnixStream::from(control.as_fd().try_clone_to_owned()?);
    manager.peer_addr()?;
    let link = Link {
        ethernet: ethernet.as_fd(),
        manager: control.as_fd(),
    };
    let mut size = [0; 4];
    manager.read_exact(&mut size)?;
    let len = u32::from_le_bytes(size) as usize;
    if !(1..=65536).contains(&len) {
        return Err(io::Error::other("invalid attachment length"));
    }
    let mut bytes = vec![0; len];
    manager.read_exact(&mut bytes)?;
    let s: Selection = serde_json::from_slice(&bytes)
        .map_err(|_| io::Error::other("invalid attachment selection"))?;
    let mut key = [0; 32];
    manager.read_exact(&mut key)?;
    let grant = |generation| Grant::new(s.card, s.owner, s.attachment, s.session, generation, key);
    grant(s.minimum_generation)?;
    let mut root = [0; 32];
    if matches!(&s.export, Export::Filesystem { .. }) {
        manager.read_exact(&mut root)?;
    }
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
    let ready = |mut manager: &UnixStream, generation: u64, geometry: Option<Geometry>| {
        let admitted = grant(generation)?;
        let mut reply = [0; 37];
        reply[..8].copy_from_slice(&generation.to_le_bytes());
        if let Some(g) = geometry {
            reply[8..16].copy_from_slice(&(g.capacity / 512).to_le_bytes());
            reply[16..36].copy_from_slice(&g.serial);
            reply[36] = u8::from(g.read_only);
        }
        manager.write_all(&reply)?;
        Ok(admitted)
    };
    let id = s
        .pool
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let target = Target {
        devices: &s.devices,
        locks: Path::new("/run/tidefs/import"),
        metadata: &Path::new("/run/tidefs/pools").join(id),
        pool: s.pool,
        pool_name: &s.pool_name,
        name: &s.name,
        dataset: s.dataset,
        minimum_generation: s.minimum_generation,
        confirm_root: s.recovery.then_some(&confirm_root),
    };
    // Count actual dispatches, not cached replies. Bound the report by
    // operation classes, independent of the lifetime of the attachment.
    let mut counts = [0u64; 5];
    let closed = match s.export {
        Export::Volume { read_only } => target.serve_volume(
            link,
            read_only,
            |geometry, generation| ready(&manager, generation, Some(geometry)),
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
            |generation| ready(&manager, generation, None),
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
