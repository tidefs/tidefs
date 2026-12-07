// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Physical envelope only. A matching count authenticates neither contents nor owner.
/// Return the nonzero frame count only if the physical length, reserved bytes,
/// and caller-supplied bound match the declared format-1 object.
pub fn pack_frame_count(header: &[u8], size: u64, limit: usize) -> Option<usize> {
    if header.len() != 4096
        || &header[..8] != b"TIDEPK01"
        || header[12..16] != [0; 4]
        || header[80..].iter().any(|b| *b != 0)
    {
        return None;
    }
    let n = u32::from_le_bytes(header[8..12].try_into().ok()?);
    let bytes = (1 + u64::from(n)) * 4096;
    (n != 0 && n as usize <= limit && bytes == size).then_some(n as usize)
}
