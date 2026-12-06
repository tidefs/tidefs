// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_types_vfs_core::{read_root_directory, ROOT_INODE_ID};

pub(super) fn read(
    view: &AttachedNamespace,
    handles: &file_handles::Handles,
    owner: (u32, u32),
    request_owner: (u32, u32),
    node: u64,
    raw: &[u8; 40],
) -> std::result::Result<Vec<u8>, i32> {
    let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
    let wide = |i: usize| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
    if request_owner != owner {
        return Err(13);
    }
    if !handles.holds_dir(node, wide(0)) {
        return Err(9);
    }
    if word(20) != 0 || word(32) & !handles.dir_mask() != 0 || word(36) != 0 {
        return Err(95);
    }
    // All handles refer to the same immutable directory for this attachment.
    let entries = view.entries().map_err(|_| 5)?;
    let budget = word(16) as usize;
    let mut page = Vec::new();
    read_root_directory(
        &entries,
        usize::try_from(wide(8)).ok(),
        |ino, next, name| {
            let kind: u32 = if ino == ROOT_INODE_ID { 4 } else { 8 }; // Linux DT_DIR / DT_REG
            let cost = include!("dir-cost.inc");
            if cost > budget - page.len() {
                return false;
            }
            let at = page.len();
            page.resize(at + cost, 0);
            let row = &mut page[at..];
            row[..8].copy_from_slice(&ino.get().to_le_bytes());
            row[8..16].copy_from_slice(&next.to_le_bytes());
            row[16..20].copy_from_slice(&(name.len() as u32).to_le_bytes());
            row[20..24].copy_from_slice(&kind.to_le_bytes());
            row[24..24 + name.len()].copy_from_slice(name);
            true
        },
    )
    .map_err(|_| 22)?;
    Ok(page)
}
