// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Join the exact requested catalog path to a typed immutable root.
use super::{
    catalog_wire::{self, Rows},
    dirty,
    pool_root_wire::{Dataset, Root},
    unsupported,
};
use kernel::{error::code, prelude::*};

#[derive(Clone, Copy)]
pub(crate) enum TargetKind {
    Filesystem = 1,
    Volume = 2,
}

#[inline(never)]
pub(crate) fn resolve(
    bytes: &[u8],
    name: &str,
    device: [u8; 16],
    frontier: u64,
    kind: TargetKind,
    write: bool,
) -> Result<(usize, Dataset)> {
    let root = Root::decode(bytes).map_err(|reason| {
        pr_err!("ordinary member: {}\n", reason);
        dirty()
    })?;
    if root.replica.is_some() || (write && !root.properties.is_empty()) {
        return Err(unsupported());
    }
    if let Some(raw) = root.member_frontiers.get(..24) {
        let next = u64::from_le_bytes(raw[16..].try_into().map_err(|_| dirty())?);
        if root.member_frontiers.len() != 24 || raw[..16] != device || next == 0 || next > frontier
        {
            return Err(dirty());
        }
    }
    let mut previous = None;
    for row in root.datasets() {
        if previous.is_some_and(|p| p >= row.id)
            || !matches!(row.kind, 1..=3)
            || (row.kind != 1 && row.reserved != 0)
            || (write && row.reserved != 0)
        {
            return Err(dirty());
        }
        previous = Some(row.id);
    }
    let mut rows = Rows::decode(root.catalog).ok_or(dirty())?;
    if rows.remaining as usize != root.dataset_count() {
        return Err(dirty());
    }
    let mut seen = KVVec::from_elem(false, root.dataset_count(), GFP_KERNEL)?;
    let mut previous = None;
    let mut result = None;
    while rows.remaining != 0 {
        let row = rows.row().ok_or(dirty())?;
        if previous.is_some_and(|p| p >= row.path)
            || row.lifecycle > 2
            || row.sync > 2
            || catalog_wire::validate_path(row.path).is_err()
        {
            return Err(dirty());
        }
        previous = Some(row.path);
        // The bounded writer does not yet resolve inherited properties.
        // Unrelated properties on another dataset are not its authority.
        if write
            && (row.path == name
                || name
                    .strip_prefix(row.path)
                    .is_some_and(|tail| tail.starts_with('/')))
            && (!row.properties.is_empty()
                || row.flags & 1 != 0
                || row.sync != 0
                || row.lifecycle != 0)
        {
            return Err(unsupported());
        }
        let (index, typed) = by_id(&root, row.id).ok_or(dirty())?;
        if typed.kind != row.kind || core::mem::replace(&mut seen[index], true) {
            return Err(dirty());
        }
        // [published] is a lineage-validation bit for snapshots/clones,
        // not visibility of a typed live root in this committed Pool root.
        if row.path == name {
            result = Some(if row.kind != kind as u8 || row.lifecycle != 0 {
                match kind {
                    TargetKind::Volume => pr_info!(
                        "ordinary member: selected catalog entry is not an active volume\n"
                    ),
                    TargetKind::Filesystem => pr_info!(
                        "ordinary member: selected catalog entry is not an active filesystem\n"
                    ),
                }
                Err(unsupported())
            } else {
                Ok((index, typed))
            });
        }
    }
    if !rows.finished() {
        return Err(dirty());
    }
    result.ok_or_else(|| {
        match kind {
            TargetKind::Volume => {
                pr_info!("ordinary member: volume path is absent from the committed catalog\n")
            }
            TargetKind::Filesystem => {
                pr_info!("ordinary member: filesystem path is absent from the committed catalog\n")
            }
        }
        code::ENOENT
    })?
}

fn by_id(root: &Root<'_>, id: [u8; 16]) -> Option<(usize, Dataset)> {
    let (mut lo, mut hi) = (0, root.dataset_count());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let row = root.dataset(mid)?;
        match row.id.cmp(&id) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return Some((mid, row)),
        }
    }
    None
}
