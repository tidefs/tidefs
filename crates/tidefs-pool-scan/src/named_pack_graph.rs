// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded observation of the block graph below a held pack directory.

use super::{
    linux_btrfs_block_nodes, linux_loop_pack_dependencies, linux_pack_external_log_block_node,
};
use rustix::fs::{major, minor, open, Mode, OFlags};
use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

pub struct LinuxPackBacking {
    dependencies: HashSet<PathBuf>,
}

impl LinuxPackBacking {
    /// The operator must keep the mount and block graph stable. Unknown
    /// filesystems and incomplete walks cannot certify independence.
    pub fn inspect(dir: &File) -> io::Result<Self> {
        Ok(Self {
            dependencies: block_dependencies(dir)?,
        })
    }

    pub fn contains(&self, serving: &Path) -> bool {
        let dependencies = &self.dependencies;
        include!("named_pack_block_dependency.inc")
    }

    /// Reject opaque frontends and devices known to lose their contents
    /// on reboot. The kernel graph does not certify durability of hardware.
    pub fn verify_independent(&self) -> io::Result<()> {
        let dependencies = &self.dependencies;
        if include!("named_pack_ublk_dependency.inc") {
            return Err(io::Error::other(
                "pack directory depends on an unverified ublk attachment",
            ));
        }
        if include!("named_pack_nbd_dependency.inc") {
            return Err(io::Error::other(
                "pack directory depends on an unverified NBD attachment",
            ));
        }
        if include!("named_pack_iscsi_dependency.inc") {
            return Err(io::Error::other(
                "pack directory depends on an unverified iSCSI attachment",
            ));
        }
        if include!("named_pack_ram_dependency.inc") {
            return Err(io::Error::other(
                "pack directory depends on a volatile RAM block device",
            ));
        }
        Ok(())
    }
}

fn block_dependencies(dir: &File) -> io::Result<HashSet<PathBuf>> {
    const GRAPH_EDGES: usize = include!("named_pack_graph_limit.inc");
    let nodes = match linux_btrfs_block_nodes(dir, GRAPH_EDGES)? {
        Some(nodes) => nodes,
        None => {
            let journal = linux_pack_external_log_block_node(dir)?;
            let data = block_path(dir.metadata()?.dev())
                .ok_or_else(|| io::Error::other("pack filesystem has no block device identity"))?
                .canonicalize()?;
            std::iter::once(data).chain(journal).collect()
        }
    };
    let mut remaining = include!("named_pack_graph_charge_roots.inc")
        .ok_or_else(|| io::Error::other("named-pack block dependency budget exceeded"))?;
    let mut pending = nodes;
    let mut dependencies = HashSet::new();
    while let Some(backing) = pending.pop() {
        if !dependencies.insert(backing.clone()) {
            continue;
        }
        let mut follow = |dependency: PathBuf| -> io::Result<()> {
            remaining = include!("named_pack_graph_charge.inc")
                .ok_or_else(|| io::Error::other("named-pack block dependency budget exceeded"))?;
            pending.push(dependency.canonicalize()?);
            Ok(())
        };
        if backing.join("partition").try_exists()? {
            let parent = backing
                .parent()
                .ok_or_else(|| io::Error::other("named-pack partition has no block parent"))?;
            follow(parent.to_path_buf())?;
        } else {
            for entry in fs::read_dir(backing.join("slaves"))? {
                follow(entry?.path())?;
            }
            if backing.join("loop").try_exists()? {
                // An anonymous backing filesystem may still depend on this
                // attachment. Do not treat an unknown edge as a leaf.
                let (source, journal) = loop_pack_dependencies(&backing)?;
                let (source, journal) = include!("named_pack_loop_source.inc")
                    .ok_or_else(|| io::Error::other("loop backing has no block device identity"))?;
                follow(source)?;
                if let Some(journal) = journal {
                    follow(journal)?;
                }
            }
        }
    }
    Ok(dependencies)
}

fn block_path(dev: u64) -> Option<PathBuf> {
    let device_major = major(dev);
    (device_major != 0)
        .then(|| PathBuf::from(format!("/sys/dev/block/{device_major}:{}", minor(dev))))
}

fn loop_pack_dependencies(node: &Path) -> io::Result<(u64, Option<PathBuf>)> {
    let name = node
        .file_name()
        .ok_or_else(|| io::Error::other("loop device has no name"))?;
    let file = File::from(open(
        Path::new("/dev").join(name),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.file_type().is_block_device()
        || block_path(metadata.rdev())
            .is_none_or(|path| path.canonicalize().ok().as_deref() != Some(node))
    {
        return Err(io::Error::other("loop device identity differs from sysfs"));
    }
    linux_loop_pack_dependencies(&file, node)
}
