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

/// The append-only writer has no durable high watermark for unpublished I/O.
/// Skip even unparseable/torn bytes and gaps before them. Do not repair them,
/// truncate the member, or use the bytes to reconstruct a user's transaction.
pub(super) fn after_abandoned(file: &File, start: u64, mut end: u64) -> Result<u64, Error> {
    let mut buffer = vec![0; 128 * 1024];
    while end > start {
        let count = (end - start).min(buffer.len() as u64) as usize;
        let offset = end - count as u64;
        file.read_exact_at(&mut buffer[..count], offset)?;
        if let Some(i) = buffer[..count].iter().rposition(|b| *b != 0) {
            return Ok(offset + (i as u64 / BLOCK + 1) * BLOCK);
        }
        end = offset;
    }
    Ok(start)
}
