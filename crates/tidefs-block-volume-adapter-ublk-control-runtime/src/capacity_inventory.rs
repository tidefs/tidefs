// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read-only inventory, not a receipt for later I/O. Diskseq brackets a row,
//! not the whole listing. No block device is opened or waited on.
use super::{
    block_sysfs::{self, read_attribute},
    ublk_block_device_path, DeviceCapacity,
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};
#[path = "inventory_rule.rs"]
mod rule;
fn id(name: &OsStr) -> Option<u32> {
    let suffix = name.to_str()?.strip_prefix("ublkb")?;
    let id = suffix.parse::<u32>().ok()?;
    (suffix == id.to_string()).then_some(id)
}
fn invalid(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid {}", path.display()),
    )
}
// A missing sequence attribute is not by itself evidence that the disk is gone.
fn sequence(sys: &Path) -> io::Result<Option<u64>> {
    match read_attribute(sys, "diskseq") {
        Ok(0) => Err(invalid(&sys.join("diskseq"))),
        Ok(n) => Ok(Some(n)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::metadata(sys) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
            Ok(_) => Err(e),
        },
        Err(e) => Err(e),
    }
}

fn sample<T>(
    sys: &Path,
    node: &Path,
    read: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let Some(before) = sequence(sys)? else {
        return Ok(None);
    };
    // Recheck the incarnation even if an attribute vanished in the middle.
    let row = (|| {
        let p = sys.join("dev");
        let dev = fs::read_to_string(&p)?;
        let (a, b) = dev.trim().split_once(':').ok_or_else(|| invalid(&p))?;
        let sysdev = (
            a.parse().map_err(|_| invalid(&p))?,
            b.parse().map_err(|_| invalid(&p))?,
        );
        let m = fs::symlink_metadata(node)?;
        let r = m.rdev();
        let value = read(sys)?;
        Ok::<_, io::Error>((
            m.file_type().is_block_device(),
            (libc::major(r), libc::minor(r)),
            sysdev,
            value,
        ))
    })();
    let after = sequence(sys)?;
    if rule::retired(before, after) {
        return Ok(None);
    }
    let (block, dev, sysdev, value) = row?;
    if !rule::keep(block, dev, sysdev, before, after.unwrap_or_default()) {
        return Err(invalid(node));
    }
    Ok(Some(value))
}
fn at<T>(id: u32, read: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<Option<T>> {
    let sys = block_sysfs::directory(id);
    sample(&sys, &ublk_block_device_path(id), read)
        .map_err(|e| io::Error::new(e.kind(), format!("sample {}: {e}", sys.display())))
}
fn scan<T>(mut row: impl FnMut(u32) -> io::Result<Option<T>>) -> io::Result<Vec<T>> {
    // readdir is not an atomic snapshot. A disappearing and re-created
    // name must not make us emit a second row for the same device number.
    let mut ids = BTreeSet::new();
    for entry in fs::read_dir(block_sysfs::WHOLE_DISKS)? {
        if let Some(id) = id(&entry?.file_name()) {
            ids.insert(id);
        }
    }
    let mut result = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(value) = row(id)? {
            result.push(value);
        }
    }
    Ok(result)
}
/// Enumerate canonical whole ublk block nodes with matching sysfs identity.
/// Removed or replaced disks are omitted; inconsistent live nodes fail the scan.
pub fn enumerate_ublk_devices() -> io::Result<Vec<(PathBuf, u32)>> {
    scan(|id| at(id, |_| Ok((ublk_block_device_path(id), id))))
}
/// Sample one current disk's capacity in 512-byte sectors and its logical
/// block size. A missing or replaced disk returns ESTALE. A stable mismatch is an error.
pub fn query_device_capacity(id: u32) -> io::Result<DeviceCapacity> {
    at(id, |sys| block_sysfs::read_capacity(sys, id))?
        .ok_or_else(|| io::Error::from_raw_os_error(libc::ESTALE))
}
/// Read current capacities. Omit only removed or replaced disks. Failure to
/// read an existing disk fails the entire inventory. This is not an atomic snapshot.
pub fn enumerate_device_capacities() -> io::Result<Vec<DeviceCapacity>> {
    scan(|id| at(id, |sys| block_sysfs::read_capacity(sys, id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_ids_reject_aliases_partitions_and_overflow() {
        assert_eq!(id(OsStr::new("ublkb0")), Some(0));
        assert_eq!(id(OsStr::new("ublkb4294967295")), Some(u32::MAX));
        for name in [
            "ublkb",
            "ublkb00",
            "ublkb+4",
            "ublkb1p1",
            "ublkb4294967296",
            "ublkc0",
        ] {
            assert_eq!(id(OsStr::new(name)), None, "{name}");
        }
    }

    #[test]
    fn only_a_removed_or_replaced_disk_hides_a_failed_read() {
        let tmp = tempfile::tempdir().unwrap();
        let sys = tmp.path().join("ublkb1");
        let node = tmp.path().join("not-a-block-node");
        let read = |p: &Path| read_attribute::<u64>(p, "size");
        assert_eq!(sample(&sys, &node, read).unwrap(), None);
        fs::create_dir(&sys).unwrap();
        assert_eq!(
            sample(&sys, &node, read).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::write(sys.join("diskseq"), "17").unwrap();
        fs::write(sys.join("dev"), "7:1").unwrap();
        fs::write(&node, "").unwrap();
        assert_eq!(
            sample(&sys, &node, read).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            sample(&sys, &node, |_| Ok(42)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            sample(&sys, &node, |p| {
                fs::write(p.join("diskseq"), "18")?;
                read(p)
            })
            .unwrap(),
            None
        );
        assert_eq!(
            sample(&sys, &node, |p| {
                fs::remove_dir_all(p)?;
                read(p)
            })
            .unwrap(),
            None
        );
    }
}
