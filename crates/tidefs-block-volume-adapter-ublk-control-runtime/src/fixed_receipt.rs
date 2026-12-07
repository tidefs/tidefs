// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Boot-local identity for a canonical fixed-device attachment. A device path
//! or server PID alone can be reused. Keep the file returned by `open`; never
//! verify one descriptor and then reopen its path for I/O.
use super::{
    issue_get_dev_info2, ublk_block_device_path, TIDEFS_UBLK_ADD_DEV_REQUIRED_FEATURES,
    TIDEFS_UBLK_FIXED_FEATURES,
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::fs::{FileTypeExt, OpenOptionsExt},
    },
};
#[path = "fixed_receipt_rule.rs"]
mod rule;
/// Device incarnation, not a credential or durable dataset identity. Use
/// only a receipt obtained from the trusted process serving the chosen target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedDeviceReceipt {
    /// Number assigned by ADD_DEV, used to derive /dev/ublkbN.
    pub dev_id: u32,
    /// PID supplied to START_DEV in the server's PID namespace.
    pub server_pid: i32,
    /// Linux boot UUID from procfs.
    pub boot_id: String,
    /// Kernel disk sequence number within this boot.
    pub diskseq: u64,
}
fn stale() -> io::Error {
    io::Error::from_raw_os_error(libc::ESTALE)
}
fn boot() -> io::Result<String> {
    let s = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let s = s.trim();
    if s.len() != 36
        || !s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err(stale());
    }
    Ok(s.to_owned())
}
fn owner(fd: BorrowedFd<'_>, id: u32, pid: i32) -> io::Result<()> {
    let i = issue_get_dev_info2(fd, id)
        .map_err(|e| io::Error::other(format!("GET_DEV_INFO2: {e:?}")))?;
    let required = TIDEFS_UBLK_FIXED_FEATURES.bits();
    let forbidden = TIDEFS_UBLK_ADD_DEV_REQUIRED_FEATURES.bits() & !required;
    if !rule::owns(id, pid, &i, required, forbidden) {
        return Err(stale());
    }
    Ok(())
}
impl FixedDeviceReceipt {
    /// Sample the started device without opening its data node; that open can
    /// wait for partition I/O, which this very server must service.
    pub fn from_started(control: BorrowedFd<'_>, id: u32) -> io::Result<Self> {
        let pid = i32::try_from(std::process::id()).map_err(|_| stale())?;
        owner(control, id, pid)?;
        let boot_id = boot()?;
        let diskseq =
            super::block_sysfs::read_attribute(&super::block_sysfs::directory(id), "diskseq")
                .map_err(|e| {
                    if e.kind() == io::ErrorKind::InvalidData {
                        stale()
                    } else {
                        e
                    }
                })?;
        if diskseq == 0 {
            return Err(stale());
        }
        owner(control, id, pid)?;
        Ok(Self {
            dev_id: id,
            server_pid: pid,
            boot_id,
            diskseq,
        })
    }
    /// Validate the control owner around open, and compare the sequence of
    /// the actual open file with the receipt. Fails closed on missing evidence.
    pub fn open(&self, writable: bool) -> io::Result<File> {
        self.open_with_flags(writable, 0)
    }
    /// Keep a checked direct descriptor, without a buffered kernel client cache.
    pub fn open_direct(&self, writable: bool) -> io::Result<File> {
        self.open_with_flags(writable, libc::O_DIRECT)
    }
    fn open_with_flags(&self, writable: bool, flags: i32) -> io::Result<File> {
        let c = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/ublk-control")?;
        owner(c.as_fd(), self.dev_id, self.server_pid)?;
        let f = OpenOptions::new()
            .read(true)
            .write(writable)
            .custom_flags(libc::O_NOFOLLOW | flags)
            .open(ublk_block_device_path(self.dev_id))?;
        if !f.metadata()?.file_type().is_block_device() {
            return Err(stale());
        }
        let mut seq = 0u64;
        // SAFETY: Linux BLKGETDISKSEQ (_IOR(0x12,128,__u64)) writes one u64
        // to the supplied live, aligned local; f owns the fd for the call.
        if unsafe { libc::ioctl(f.as_raw_fd(), libc::_IOR::<u64>(0x12, 128), &mut seq) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if !rule::incarnation(&self.boot_id, &boot()?, self.diskseq, seq) {
            return Err(stale());
        }
        owner(c.as_fd(), self.dev_id, self.server_pid)?;
        Ok(f)
    }
}
