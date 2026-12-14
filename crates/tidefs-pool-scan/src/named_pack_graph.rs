// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded observation of the block graph below a held pack directory.

use super::named_pack_dm::verify_snapshot_policy;
use super::{linux_btrfs_block_nodes, linux_loop_pack_dependencies, linux_pack_filesystem_backing};
use rustix::fs::{major, minor, open, statx, AtFlags, Mode, OFlags, StatxFlags};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

const GRAPH_EDGES: usize = include!("named_pack_graph_limit.inc");

#[derive(Debug)]
pub struct LinuxPackBacking {
    dependencies: HashSet<PathBuf>,
    ext4_mount_options: HashSet<PathBuf>,
    btrfs_mount_id: Option<u64>,
    dm_nodes: Vec<PathBuf>,
}

/// The verified filesystem hosting a directory or a loop image. A loop
/// backed directly by a block device has no extra filesystem observations.
#[derive(Default)]
pub(super) struct FilesystemBacking {
    pub(super) external_log: Option<PathBuf>,
    pub(super) ext4_options: Option<PathBuf>,
}

impl LinuxPackBacking {
    /// The operator must keep the mount and block graph stable. Unknown
    /// filesystems and incomplete walks cannot certify independence.
    pub fn inspect(dir: &File) -> io::Result<Self> {
        let mut ext4_mount_options = HashSet::new();
        let (nodes, btrfs_mount_id) = match linux_btrfs_block_nodes(dir, GRAPH_EDGES)? {
            Some(nodes) => {
                let mount = statx(dir, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
                if mount.stx_mask & StatxFlags::MNT_ID.bits() == 0 || mount.stx_mnt_id == 0 {
                    return Err(io::Error::other("Btrfs pack backing has no mount identity"));
                }
                (nodes, Some(mount.stx_mnt_id))
            }
            None => {
                let filesystem = linux_pack_filesystem_backing(dir)?;
                ext4_mount_options.extend(filesystem.ext4_options);
                let data = block_path(dir.metadata()?.dev())
                    .ok_or_else(|| {
                        io::Error::other("pack filesystem has no block device identity")
                    })?
                    .canonicalize()?;
                (
                    std::iter::once(data)
                        .chain(filesystem.external_log)
                        .collect(),
                    None,
                )
            }
        };
        let dependencies = block_dependencies(nodes, &mut ext4_mount_options)?;
        let mut dm_nodes = Vec::new();
        for node in &dependencies {
            if node.join("dm").try_exists()? {
                dm_nodes.push(node.clone());
            }
        }
        Ok(Self {
            dependencies,
            ext4_mount_options,
            btrfs_mount_id,
            dm_nodes,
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
        self.verify_custody_policy()
    }

    /// Recheck effective policies that can change without changing an inode.
    pub fn verify_custody_policy(&self) -> io::Result<()> {
        verify_snapshot_policy(&self.dm_nodes)?;
        const OPTIONS_LIMIT: u64 = 4096;
        let mut options = Vec::new();
        for path in &self.ext4_mount_options {
            options.clear();
            File::open(path)?
                .take(OPTIONS_LIMIT + 1)
                .read_to_end(&mut options)?;
            if options.len() as u64 > OPTIONS_LIMIT || !include!("named_pack_ext4_barriers_on.inc")
            {
                return Err(io::Error::other(
                    "ext4 pack backing requires write barriers",
                ));
            }
        }
        if let Some(id) = self.btrfs_mount_id {
            let mountinfo = File::open("/proc/self/mountinfo")?;
            verify_btrfs_write_barriers(mountinfo, id)?;
        }
        Ok(())
    }
}

// Mountinfo reports Btrfs's effective superblock options. The held
// directory keeps the mount ID live; it need not have a unique st_dev or path.
fn verify_btrfs_write_barriers(mountinfo: impl Read, id: u64) -> io::Result<()> {
    const MOUNTINFO_LIMIT: u64 = 1024 * 1024;
    let id = id.to_string();
    let mut rows = BufReader::new(mountinfo.take(MOUNTINFO_LIMIT));
    let mut row = Vec::new();
    while rows.read_until(b'\n', &mut row)? != 0 {
        let Some(row_bytes) = row.strip_suffix(b"\n") else {
            break;
        };
        let mut fields = row_bytes.split(|&byte| byte == b' ');
        if fields.next() == Some(id.as_bytes()) {
            let mut fields = fields.skip(5);
            if fields.find(|field| *field == b"-").is_none() || fields.next() != Some(b"btrfs") {
                break;
            }
            let (Some(_source), Some(options), None) =
                (fields.next(), fields.next(), fields.next())
            else {
                break;
            };
            if !matches!(
                options.split(|&byte| byte == b',').next(),
                Some(b"rw" | b"ro")
            ) {
                break;
            }
            if !include!("named_pack_btrfs_barriers_on.inc") {
                return Err(io::Error::other(
                    "Btrfs pack backing requires write barriers",
                ));
            }
            return Ok(());
        }
        row.clear();
    }
    Err(io::Error::other(
        "cannot observe Btrfs pack backing mount options",
    ))
}

fn block_dependencies(
    nodes: Vec<PathBuf>,
    ext4_mount_options: &mut HashSet<PathBuf>,
) -> io::Result<HashSet<PathBuf>> {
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
                let (source, filesystem) = loop_pack_dependencies(&backing)?;
                ext4_mount_options.extend(filesystem.ext4_options);
                let journal = filesystem.external_log;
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

pub(super) fn block_path(dev: u64) -> Option<PathBuf> {
    let device_major = major(dev);
    (device_major != 0)
        .then(|| PathBuf::from(format!("/sys/dev/block/{device_major}:{}", minor(dev))))
}

fn loop_pack_dependencies(node: &Path) -> io::Result<(u64, FilesystemBacking)> {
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

#[cfg(test)]
mod tests {
    use super::verify_btrfs_write_barriers;

    #[test]
    fn observes_only_the_held_btrfs_mount() {
        let rows = b"25 1 0:44 /nobarrier /backing rw - btrfs /dev/vdb rw,space_cache=v2\n\
                     31 1 0:44 / /alias rw shared:4 - btrfs /dev/vdb rw,nobarrier,space_cache=v2\n";
        assert!(verify_btrfs_write_barriers(&rows[..], 25).is_ok());
        let error = verify_btrfs_write_barriers(&rows[..], 31).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Btrfs pack backing requires write barriers"
        );
        assert!(verify_btrfs_write_barriers(&rows[..], 3).is_err());
        assert!(verify_btrfs_write_barriers(&rows[..rows.len() - 1], 31).is_err());
        assert!(verify_btrfs_write_barriers(
            &b"25 1 0:44 / /backing rw - ext4 /dev/vdb rw\n"[..],
            25
        )
        .is_err());
    }
}
