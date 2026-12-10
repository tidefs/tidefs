// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::num::NonZeroU64;
use tidefs_local_member::FileRegion;

/// The guest owns its current offset. No seek changes a handle, lookup credit,
/// file contents or placement. The pinned size is sufficient for a dense file.
pub(super) fn position(
    view: &mut impl FileNamespace,
    handles: &file_handles::Handles,
    owner: (u32, u32),
    request_owner: (u32, u32),
    node: u64,
    raw: &[u8; 24],
) -> std::result::Result<u64, i32> {
    let fh = u64::from_le_bytes(raw[..8].try_into().unwrap());
    let offset = u64::from_le_bytes(raw[8..16].try_into().unwrap());
    let whence = u32::from_le_bytes(raw[16..20].try_into().unwrap());
    let padding = u32::from_le_bytes(raw[20..].try_into().unwrap());
    let held = handles.holds(node, fh);
    let region = include!("seek-region.inc");
    let denied: Option<i32> = include!("seek-gate.inc");
    if let Some(errno) = denied {
        return Err(errno);
    }
    view.seek(NonZeroU64::new(node).ok_or(9)?, offset, region.ok_or(22)?)
        .map_err(|_| 5)?
        .ok_or(6)
}
