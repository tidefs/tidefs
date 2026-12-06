// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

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
    let rows = [(b".".as_slice(), 1, 4u32), (b"..".as_slice(), 1, 4u32)]
        .into_iter()
        .chain(
            entries
                .iter()
                .map(|(name, id)| (name.as_slice(), id.get(), 8u32)),
        );
    let count = entries.len() + 2;
    let offset = wide(8);
    let start: usize = (include!("dir-index.inc"))?;
    let budget = word(16) as usize;
    let mut page = Vec::new();
    for (i, (name, id, kind)) in rows.enumerate().skip(start) {
        let cost = include!("dir-cost.inc");
        if cost > budget - page.len() {
            return include!("dir-full.inc");
        }
        let at = page.len();
        page.resize(at + cost, 0);
        let row = &mut page[at..];
        row[..8].copy_from_slice(&id.to_le_bytes());
        row[8..16].copy_from_slice(&(i as u64 + 1).to_le_bytes());
        row[16..20].copy_from_slice(&(name.len() as u32).to_le_bytes());
        row[20..24].copy_from_slice(&kind.to_le_bytes());
        row[24..24 + name.len()].copy_from_slice(name);
    }
    Ok(page)
}
