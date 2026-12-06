// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Admission for one local regular-file backing store; no device/cluster fence.
use crate::{Error, BLOCK};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::fs::{flock, FlockOperation};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io;
use std::{fs::File, os::unix::fs::FileExt};
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn lock(_: &File, _: bool) -> Result<(), Error> {
    Err(Error::UnsupportedBacking)
}

// A successful flock alone does not establish that the filesystem is local.
// This is an admission restriction, not a certificate for any controller.
pub(super) fn local_backing(file: &File) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    let admitted = {
        let st = rustix::fs::fstatfs(file).map_err(io::Error::from)?;
        // ext filesystem family, XFS, Btrfs (Linux UAPI magic.h).
        matches!(st.f_type as u32, 0xef53 | 0x58465342 | 0x9123683e)
    };
    #[cfg(target_os = "macos")]
    let admitted = {
        let st = rustix::fs::fstatfs(file).map_err(io::Error::from)?;
        st.f_flags & libc::MNT_LOCAL as u32 != 0
            && st.f_fstypename[..5]
                .iter()
                .map(|&ch| ch as u8)
                .eq(*b"apfs\0")
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let admitted = {
        let _ = file;
        false
    };
    if admitted {
        Ok(())
    } else {
        Err(Error::UnsupportedBacking)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn lock(file: &File, writer: bool) -> Result<(), Error> {
    let op = if writer {
        FlockOperation::NonBlockingLockExclusive
    } else {
        FlockOperation::NonBlockingLockShared
    };
    match flock(file, op).map_err(io::Error::from) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(Error::MemberBusy),
        Err(e) => Err(Error::Io(e)),
    }
}

#[path = "import_extent.rs"]
mod extent;
#[path = "import_scan.rs"]
mod scan;

// Keep OS error translation separate from the checked range decisions. The
// backup identity label lies beyond the scan, so ENXIO does not certify EOF.
fn data_run(file: &File, start: u64, end: u64) -> Result<(u64, u64), Error> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::{
            fs::{seek, SeekFrom},
            io::Errno,
        };
        let query = |whence| match seek(file, whence) {
            Ok(n) => Ok(Some(n)),
            Err(Errno::INVAL | Errno::OPNOTSUPP) => Ok(None),
            Err(e) => Err(Error::Io(io::Error::from(e))),
        };
        extent::range(
            start,
            end,
            |at| query(SeekFrom::Data(at)),
            |at| query(SeekFrom::Hole(at)),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = file;
        extent::range(start, end, |_| Ok(None), |_| Ok(None))
    }
}

/// Reserve through the last nonzero byte, without interpreting abandoned
/// frames. Where hole reporting is unsupported, scan the remaining bytes.
pub(super) fn after_abandoned(file: &File, start: u64, end: u64) -> Result<u64, Error> {
    scan::run(
        start,
        end,
        &mut vec![0; 128 * 1024],
        |cursor, end| data_run(file, cursor, end),
        |offset, b| Ok(file.read_exact_at(b, offset)?),
    )
}
#[cfg(test)]
#[path = "import_scan_tests.rs"]
mod scan_tests;
