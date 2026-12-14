// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read quota state on the filesystem of an already opened descriptor.
use std::{fs::File, io, os::fd::AsRawFd};

const GROUP: u32 = 1;
const PROJECT: u32 = 2;
const GET_QUOTA: u32 = 0x800007;
const GET_STATE_V1: u32 = 0x5808;
const VALID_BLOCK_LIMIT: u32 = 1;
const VALID_INODE_LIMIT: u32 = 1 << 2;
const REQUIRED_FLAGS: u16 = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5);

// Linux UAPI fs_quota_statv v1: fields beyond the flag word aren't used.
#[repr(C)]
struct QuotaState {
    version: u8,
    pad: u8,
    flags: u16,
    remaining: [u32; 39],
}

// Linux UAPI if_dqblk. Explicit trailing storage also accommodates the
// native ABI with 64-bit alignment.
#[repr(C)]
#[derive(Default)]
struct QuotaRecord {
    hard_kib: u64,
    before_inode_hard_limit: [u64; 2],
    hard_inodes: u64,
    after_inode_hard_limit: [u64; 4],
    valid: u32,
    pad: u32,
}

const _: () = {
    assert!(std::mem::size_of::<QuotaState>() == 160);
    assert!(std::mem::offset_of!(QuotaState, flags) == 2);
    assert!(std::mem::size_of::<QuotaRecord>() == 72);
    assert!(std::mem::offset_of!(QuotaRecord, hard_inodes) == 24);
    assert!(std::mem::offset_of!(QuotaRecord, valid) == 64);
};

pub struct HardQuotaLimits {
    pub blocks_kib: u64,
    pub inodes: Option<u64>,
}

/// Allocate the whole range on this inode without extending its file size.
/// Unlike POSIX emulation, this does not write zeroes if allocation is unsupported.
pub fn reserve_extent(file: &File, bytes: u64) -> io::Result<()> {
    let len = libc::off_t::try_from(bytes).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: the live descriptor is borrowed; the offsets are passed by value.
    if unsafe { libc::fallocate(file.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, 0, len) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Enforced limits for the project and group on the same filesystem.
/// Block limits, and inode limits when requested, must be present and nonzero.
pub fn hard_limits(file: &File, project: u32, group: u32, require_inodes: bool)
    -> io::Result<(HardQuotaLimits, HardQuotaLimits)>
{
    let mut state = QuotaState { version: 1, pad: 0, flags: 0, remaining: [0; 39] };
    // SAFETY: Q_XGETQSTATV reads the version byte and writes at most the
    // initialized 160-byte v1 UAPI buffer. The descriptor remains borrowed.
    let result = unsafe {
        libc::syscall(libc::SYS_quotactl_fd, file.as_raw_fd(), (GET_STATE_V1 << 8) | PROJECT,
                      0u32, &mut state as *mut QuotaState)
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    if state.version != 1 || state.flags & REQUIRED_FLAGS != REQUIRED_FLAGS {
        return Err(io::Error::other("project and group quota enforcement must both be active"));
    }
    Ok((limit(file, PROJECT, project, "project", require_inodes)?,
        limit(file, GROUP, group, "group", require_inodes)?))
}

fn limit(file: &File, kind: u32, id: u32, label: &str, require_inodes: bool) -> io::Result<HardQuotaLimits> {
    let mut out = QuotaRecord::default();
    // SAFETY: Q_GETQUOTA writes if_dqblk for exactly this quota ID. The
    // initialized buffer can hold either native or compat trailing padding.
    let result = unsafe {
        libc::syscall(libc::SYS_quotactl_fd, file.as_raw_fd(), (GET_QUOTA << 8) | kind,
                      id, &mut out as *mut QuotaRecord)
    };
    if result == -1 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(error.kind(), format!("{label} {id}: {error}")));
    }
    if out.valid & VALID_BLOCK_LIMIT == 0 || out.hard_kib == 0 {
        return Err(io::Error::other(format!("{label} {id} has no hard block limit")));
    }
    let inodes = (out.valid & VALID_INODE_LIMIT != 0 && out.hard_inodes != 0)
        .then_some(out.hard_inodes);
    if require_inodes && inodes.is_none() {
        return Err(io::Error::other(format!("{label} {id} has no hard inode limit")));
    }
    Ok(HardQuotaLimits { blocks_kib: out.hard_kib, inodes })
}
