// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux block observations. These reads do not establish device ownership:
//! callers bracket them with diskseq or keep the attribute descriptor open.
use crate::DeviceCapacity;
use std::{
    fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};

pub(crate) const WHOLE_DISKS: &str = "/sys/block";
/// Canonical whole-disk sysfs directory for the kernel's ublk number.
pub fn directory(id: u32) -> PathBuf {
    Path::new(WHOLE_DISKS).join(format!("ublkb{id}"))
}

/// Read one text attribute. Preserve the OS error (including disappearance)
/// and identify malformed kernel data separately from a missing attribute.
pub fn read_attribute<T: FromStr>(sys: &Path, key: &str) -> io::Result<T> {
    let p = sys.join(key);
    fs::read_to_string(&p)?.trim().parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed {}", p.display()),
        )
    })
}
/// Linux publishes `size` in fixed 512-byte sectors, not in logical blocks.
/// The caller is responsible for ensuring the row belongs to one incarnation.
pub fn read_capacity(sys: &Path, id: u32) -> io::Result<DeviceCapacity> {
    Ok(DeviceCapacity {
        dev_id: id,
        sector_count: read_attribute(sys, "size")?,
        sector_size: read_attribute(sys, "queue/logical_block_size")?,
    })
}
