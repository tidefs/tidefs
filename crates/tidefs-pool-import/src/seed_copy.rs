// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Offline installation of one exported canonical Pool member.

use super::{committed_root::COMMIT_RECORD_REGION_OFFSET, DeviceHandle};
use rustix::fs::{flock, ioctl_blksszget, open, FlockOperation, Mode, OFlags};
use std::{
    fs::{self, File, Metadata},
    io::{self, Seek, SeekFrom},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};
use tidefs_auth::local_only::LocalOnlyGuard;
use tidefs_pool_scan::{linux_member_range, LinuxRangeBacking};
use tidefs_types_pool_label_core::{decode_label, PoolState, POOL_LABEL_SIZE};

const PREFIX: usize = COMMIT_RECORD_REGION_OFFSET as usize;
const CHUNK: usize = 1024 * 1024;

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn open_member(path: &Path, target: bool) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(bad("seed and target must be absolute local paths"));
    }
    let before = fs::symlink_metadata(path)?;
    let block = before.file_type().is_block_device();
    if !block && (target || !before.is_file()) {
        return Err(bad("target must be a whole Linux block device; source must be a device or regular image (no symlinks)"));
    }
    let mut flags = OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    flags |= if target { OFlags::RDWR } else { OFlags::RDONLY };
    if block {
        flags |= OFlags::EXCL;
    }
    let file = File::from(
        open(path, flags, Mode::empty())
            .map_err(|error| io::Error::other(format!("claim {}: {error}", path.display())))?,
    );
    let after = file.metadata()?;
    if block {
        if !after.file_type().is_block_device() || before.rdev() != after.rdev() {
            return Err(bad("block device changed during admission"));
        }
        let logical = ioctl_blksszget(&file)? as usize;
        if logical == 0
            || !PREFIX.is_multiple_of(logical)
            || !POOL_LABEL_SIZE.is_multiple_of(logical)
        {
            return Err(bad(
                "device logical sectors do not align with the seed label regions",
            ));
        }
    } else if !after.is_file()
        || before.dev() != after.dev()
        || before.ino() != after.ino()
        || after.uid() != rustix::process::geteuid().as_raw()
        || after.mode() & 0o022 != 0
        || after.nlink() != 1
    {
        return Err(bad(
            "seed image must be a private, operator-owned regular file with one link",
        ));
    }
    flock(&file, FlockOperation::NonBlockingLockExclusive)?;
    Ok(file)
}

fn whole_disk(file: &File, len: u64) -> io::Result<()> {
    let (backing, start, _) = linux_member_range(file, len)?;
    let LinuxRangeBacking::BlockParent(parent) = backing else {
        return Err(bad("loop-backed seed destinations are not supported"));
    };
    let dev = file.metadata()?.rdev();
    let number = format!("{}:{}", rustix::fs::major(dev), rustix::fs::minor(dev));
    if start != 0
        || fs::read_to_string(parent.join("dev"))?.trim() != number
        || parent.join("partition").try_exists()?
        || parent.join("loop").try_exists()?
        || fs::read_dir(parent.join("slaves"))?
            .next()
            .transpose()?
            .is_some()
    {
        return Err(bad(
            "seed copy requires a whole, non-stacked Linux block device",
        ));
    }
    Ok(())
}

fn stamp(md: Metadata) -> (u64, i64, i64, i64, i64) {
    (
        md.len(),
        md.mtime(),
        md.mtime_nsec(),
        md.ctime(),
        md.ctime_nsec(),
    )
}

pub enum SeedInstallMode {
    /// Copy onto an entirely blank disk.
    Blank,
    /// Publish missing labels or confirm the exact installed seed.
    Resume,
}

/// Verify the source through a path pinned to the retained open descriptor.
/// Keep the verifier's owner through transfer and release it even on error.
pub fn copy_seed<T>(
    _guard: &LocalOnlyGuard,
    source: &Path,
    target: &Path,
    mode: SeedInstallMode,
    verify: impl FnOnce(&Path) -> io::Result<T>,
    release: impl FnOnce(T) -> io::Result<()>,
) -> io::Result<()> {
    let source_file = open_member(source, false)?;
    let target_file = open_member(target, true)?;
    let len = (&source_file).seek(SeekFrom::End(0))?;
    if len != (&target_file).seek(SeekFrom::End(0))? || len <= (PREFIX + POOL_LABEL_SIZE) as u64 {
        return Err(bad(
            "seed and target must have exactly the same valid member capacity",
        ));
    }
    whole_disk(&target_file, len)?;
    let metadata = source_file.metadata()?;
    if metadata.file_type().is_block_device() {
        whole_disk(&source_file, len)?;
        if metadata.rdev() == target_file.metadata()?.rdev() {
            return Err(bad("seed and target refer to the same block device"));
        }
    }
    // Both headers must describe the same intact, exported single member.
    // The leading region stops at the commit records, not POOL_LABEL_SIZE.
    let backup = len - POOL_LABEL_SIZE as u64;
    let mut leading = vec![0; POOL_LABEL_SIZE];
    let mut trailing = vec![0; POOL_LABEL_SIZE];
    source_file.read_exact_at(&mut leading, 0)?;
    source_file.read_exact_at(&mut trailing, backup)?;
    let label = decode_label(&leading)
        .map_err(|error| io::Error::other(format!("decode source label: {error}")))?;
    let source_handle = DeviceHandle {
        device_path: source.to_path_buf(),
        device_index: 0,
        label_offset: 0,
        admitted_label: None,
        file: source_file,
    };
    let header = source_handle
        .label_write_len(&leading)
        .map_err(|error| io::Error::other(format!("decode source label regions: {error}")))?;
    if label.pool_state != PoolState::Exported
        || label.device_count != 1
        || label.device_capacity_bytes != len
        || header > PREFIX
        || leading[..header] != trailing[..header]
    {
        return Err(bad(
            "seed needs two identical exported labels for one complete member of the exact size",
        ));
    }
    let source_file = &source_handle.file;
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", source_file.as_raw_fd()));
    let before = stamp(metadata);
    let unchanged = || {
        if stamp(source_file.metadata()?) != before {
            return Err(bad("source seed changed during installation"));
        }
        Ok(())
    };
    let owner = verify(&pinned)?;
    let copied = unchanged().and_then(|()| {
        transfer(
            source_file,
            &target_file,
            backup,
            &leading[..PREFIX],
            &trailing,
            unchanged,
            mode,
        )
    });
    let released = release(owner);
    copied.and(released)
}

fn extents(start: u64, end: u64) -> impl Iterator<Item = (u64, usize)> {
    (start..end)
        .step_by(CHUNK)
        .map(move |offset| (offset, (end - offset).min(CHUNK as u64) as usize))
}

fn transfer(
    source: &File,
    target: &File,
    backup: u64,
    leading: &[u8],
    trailing: &[u8],
    unchanged: impl Fn() -> io::Result<()>,
    mode: SeedInstallMode,
) -> io::Result<()> {
    let mut bytes = vec![0; CHUNK];
    let mut seen = vec![0; CHUNK];
    let payload = || extents(PREFIX as u64, backup);
    let (write_backup, write_primary) = match mode {
        SeedInstallMode::Blank => {
            for (offset, len) in extents(0, backup + POOL_LABEL_SIZE as u64) {
                target.read_exact_at(&mut seen[..len], offset)?;
                if seen[..len].iter().any(|&byte| byte != 0) {
                    return Err(bad("target is not entirely blank; no write performed"));
                }
            }
            target.sync_all()?;
            for (offset, len) in payload() {
                source.read_exact_at(&mut bytes[..len], offset)?;
                if bytes[..len].iter().any(|&byte| byte != 0) {
                    target.write_all_at(&bytes[..len], offset)?;
                }
            }
            (true, true)
        }
        SeedInstallMode::Resume => {
            target.read_exact_at(&mut seen[..leading.len()], 0)?;
            let primary = &seen[..leading.len()];
            let write_primary = primary.iter().all(|&byte| byte == 0);
            if !write_primary && primary != leading {
                return Err(bad(
                    "target primary label region does not match the verified seed; no write performed",
                ));
            }
            let existing = &mut seen[..trailing.len()];
            target.read_exact_at(existing, backup)?;
            let write_backup = if write_primary && existing.iter().all(|&byte| byte == 0) {
                true
            } else if existing == trailing {
                false
            } else {
                return Err(bad(
                    "target backup label region does not match the verified seed; no write performed",
                ));
            };
            (write_backup, write_primary)
        }
    };
    target.sync_all()?;
    for (offset, len) in payload() {
        source.read_exact_at(&mut bytes[..len], offset)?;
        target.read_exact_at(&mut seen[..len], offset)?;
        if bytes[..len] != seen[..len] {
            return Err(io::Error::other(match mode {
                SeedInstallMode::Blank => {
                    "seed payload readback differs; do not enroll this target"
                }
                SeedInstallMode::Resume => {
                    "target payload does not match the verified seed; no write performed"
                }
            }));
        }
    }
    unchanged()?;
    // The scanner can select one intact label. Publish nothing until the
    // payload is durable and verified; never rewrite exact label bytes.
    let labels = write_backup.then_some((backup, trailing)).into_iter();
    for (offset, label) in labels.chain(write_primary.then_some((0, leading))) {
        target.write_all_at(label, offset)?;
        target.sync_all()?;
        target.read_exact_at(&mut seen[..label.len()], offset)?;
        if seen[..label.len()] != *label {
            return Err(io::Error::other(
                "seed label readback differs; do not enroll this target",
            ));
        }
    }
    Ok(())
}
