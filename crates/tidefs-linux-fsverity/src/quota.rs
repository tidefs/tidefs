// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Read quota state on the filesystem of an already opened descriptor.
use std::{fs::File, io, os::fd::AsRawFd};

const GROUP: u32 = 1;
const PROJECT: u32 = 2;
const GET_QUOTA: u32 = 0x800007;
const GET_STATE_V1: u32 = 0x5808;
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
// native ABI with 64-bit alignment. Only dqb_bhardlimit and dqb_valid matter.
#[repr(C)]
#[derive(Default)]
struct QuotaLimits {
    hard_kib: u64,
    other: [u64; 7],
    valid: u32,
    pad: u32,
}

const _: () = {
    assert!(std::mem::size_of::<QuotaState>() == 160);
    assert!(std::mem::offset_of!(QuotaState, flags) == 2);
    assert!(std::mem::size_of::<QuotaLimits>() == 72);
    assert!(std::mem::offset_of!(QuotaLimits, valid) == 64);
};

/// Enforced hard block limits in KiB. Zero or an absent limit is an error.
pub fn hard_block_limits(file: &File, project: u32, group: u32) -> io::Result<(u64, u64)> {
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
    Ok((limit(file, PROJECT, project, "project")?, limit(file, GROUP, group, "group")?))
}

fn limit(file: &File, kind: u32, id: u32, label: &str) -> io::Result<u64> {
    let mut out = QuotaLimits::default();
    // SAFETY: Q_GETQUOTA writes if_dqblk for exactly this quota ID. The
    // initialized buffer can hold either native or compat trailing padding.
    let result = unsafe {
        libc::syscall(libc::SYS_quotactl_fd, file.as_raw_fd(), (GET_QUOTA << 8) | kind,
                      id, &mut out as *mut QuotaLimits)
    };
    if result == -1 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(error.kind(), format!("{label} {id}: {error}")));
    }
    if out.valid & 1 == 0 || out.hard_kib == 0 {
        return Err(io::Error::other(format!("{label} {id} has no hard block limit")));
    }
    Ok(out.hard_kib)
}
