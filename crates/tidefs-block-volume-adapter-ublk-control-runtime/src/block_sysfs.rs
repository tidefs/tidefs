// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Linux block observations. These reads do not establish device ownership:
//! callers bracket them with diskseq or keep the attribute descriptor open.
use crate::{DeviceCapacity, UblkControlGetDevInfo2Error, UblkControlRuntime};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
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

/// Exact identity of one Linux ublk disk, valid only within the recorded boot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UblkDiskIncarnation {
    /// Number assigned by the ublk control driver.
    pub dev_id: u32,
    /// Sequence of this Linux disk, not a sector or request sequence.
    pub diskseq: u64,
    /// Kernel boot UUID from procfs.
    pub boot_id: String,
}

/// Return the current kernel boot UUID.
pub fn boot_id() -> io::Result<String> {
    let s = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let s = s.trim();
    if s.len() != 36
        || !s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
    {
        return Err(io::Error::from_raw_os_error(libc::ESTALE));
    }
    Ok(s.to_owned())
}

impl UblkDiskIncarnation {
    /// Call only after START_DEV while holding the exclusive queue character fd.
    /// Opening a freshly started block node can wait on I/O from this server.
    pub fn from_started(dev_id: u32) -> io::Result<Self> {
        let diskseq = read_attribute(&directory(dev_id), "diskseq")?;
        if diskseq == 0 {
            return Err(io::Error::from_raw_os_error(libc::ESTALE));
        }
        Ok(Self {
            dev_id,
            diskseq,
            boot_id: boot_id()?,
        })
    }

    /// Confirm that Linux no longer retains the recorded ublk slot. A missing
    /// node, a dead-but-allocated slot, and unrelated probe errors are not
    /// evidence of retirement. A new attachment must allocate its own slot.
    pub fn slot_retired(&self) -> io::Result<bool> {
        self.require_current_boot()?;
        let control = UblkControlRuntime::new()?;
        match control.get_device_info(self.dev_id) {
            Ok(_) => Ok(false),
            Err(UblkControlGetDevInfo2Error::UblkCommandErrno(libc::ENODEV)) => Ok(true),
            Err(error) => Err(io::Error::other(format!("ublk GET_DEV_INFO2: {error:?}"))),
        }
    }

    fn require_current_boot(&self) -> io::Result<()> {
        if self.diskseq == 0 || self.boot_id != boot_id()? {
            return Err(io::Error::from_raw_os_error(libc::ESTALE));
        }
        Ok(())
    }

    /// Hold the checked disk's kernel reference through the recovery commands.
    pub fn pin(&self) -> io::Result<File> {
        let stale = || io::Error::from_raw_os_error(libc::ESTALE);
        self.require_current_boot()?;
        let disk = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(crate::ublk_block_device_path(self.dev_id))?;
        if !disk.metadata()?.file_type().is_block_device() {
            return Err(stale());
        }
        let mut diskseq = 0u64;
        // SAFETY: BLKGETDISKSEQ writes one u64 to the supplied aligned local.
        if unsafe { libc::ioctl(disk.as_raw_fd(), libc::_IOR::<u64>(0x12, 128), &mut diskseq) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        if diskseq != self.diskseq {
            return Err(stale());
        }
        Ok(disk)
    }
}
