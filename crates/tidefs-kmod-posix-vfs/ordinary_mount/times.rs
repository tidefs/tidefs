// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Publish single-inode times or an empty file without changing directory rows.
use super::{
    envelope::{self, metadata_key, u64_at},
    fold::{alloc, push, replace_edge, set64, successor, verify_prepared_graph},
    namespace::{read_edge, u32_at, CTIME_OFFSET, MTIME_OFFSET},
    unlink::Retirement, wire, write,
};
use crate::{
    blake3,
    ordinary::{
        dirty, pool_keys_wire,
        pool_root_wire::{self, Dataset},
        publish::NewObject,
        receipt::VerifiedPoolRoot,
        record_wire::name_key,
        unsupported,
    },
    volume_keys_wire,
};
use kernel::{alloc::KBox, error::code, prelude::*};

const ATIME_OFFSET: usize = 80;
const ROW: usize = wire::MANIFEST_ROW_BYTES;
const FIXED: u64 = 4;

pub(super) struct Times {
    pub(super) inode: u64,
    pub(super) atime: Option<i64>,
    pub(super) mtime: Option<i64>,
    pub(super) ctime: i64,
    pub(super) truncate_birth: Option<u64>,
}

#[inline(never)]
pub(super) fn plan(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    old: &wire::Commit,
    state: &envelope::Verified,
    request: &Times,
    secret: &[u8; 32],
    before: Option<u64>,
) -> Result<KVVec<NewObject>> {
    let pool = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    if !state.inline || !pool.reclaim_cursors.is_empty() || pool.datasets().any(|d| d.kind == 3) {
        return Err(unsupported());
    }
    let generation = write::target_generation(old, state.namespace.max_data_version())?;
    if generation != reference.generation.checked_add(1).ok_or(code::EOVERFLOW)? {
        return Err(unsupported());
    }
    let id = reference.id;
    const SLOTS: u64 = wire::FILESYSTEM_ROOT_SLOT_COUNT;
    if old.transaction % SLOTS != old.slot {
        return Err(dirty());
    }
    let lower = old.transaction.checked_add(1).ok_or(code::EOVERFLOW)?.max(generation);
    let slot = (old.slot + 1) % SLOTS;
    let mut tx = lower.checked_add((slot + SLOTS - lower % SLOTS) % SLOTS).ok_or(code::EOVERFLOW)?;
    let vacant = |k| {
        [k, pool_keys_wire::placement_receipt_key(k)].into_iter().all(|key| match before {
            Some(first) => !held.index.contains_before(key, first),
            None => !held.index.contains(key),
        })
    };
    let mut chosen = None;
    for _ in 0..SLOTS {
        let keys = [
            metadata_key(id, &wire::inode_name(tx, request.inode)),
            metadata_key(id, &wire::superblock_name(tx)),
            metadata_key(id, &wire::manifest_name(tx)),
        ];
        if keys.into_iter().all(vacant) {
            chosen = Some(keys);
            break;
        }
        tx = tx.checked_add(SLOTS).ok_or(code::EOVERFLOW)?;
    }
    let [inode_key, sb_key, manifest_key] = chosen.ok_or(code::ENOSPC)?;
    let mut retirement = if let Some(birth) = request.truncate_birth {
        let (_, actual_birth, _, _) = state.namespace.truncate_base(request.inode)?;
        if actual_birth != birth || request.atime.is_some() || request.mtime != Some(request.ctime) {
            return Err(unsupported());
        }
        Some(KBox::new(Retirement::for_truncate(held, id, request.inode, state)?, GFP_KERNEL)?)
    } else {
        None
    };
    let mut manifest = alloc(&state.manifest[..wire::MANIFEST_HEADER])?;
    let rows = state.manifest.get(wire::MANIFEST_HEADER..).ok_or_else(dirty)?;
    let inode_row = state.namespace.inode_row(request.inode)?;
    let mut inode = None;
    let mut sb = alloc(&state.superblock)?;
    set64(&mut sb, 20, generation);
    let mut sb_row = None;
    let objects = held.objects();
    for (i, original) in rows.chunks_exact(ROW).enumerate() {
        if let Some(removed) = retirement.as_mut() {
            if removed.drop_edge(&objects, original, id, old.transaction)? {
                continue;
            }
        }
        let mut row = *<&[u8; ROW]>::try_from(original).map_err(|_| dirty())?;
        match row[0] {
            1 if sb_row.is_none() => sb_row = Some(manifest.len()),
            1 => return Err(dirty()),
            2 if i == inode_row => {
                let mut bytes = read_edge(&objects, &row, 144)?;
                if bytes.len() != 144 || !bytes.starts_with(&wire::INODE_MAGIC)
                    || u64_at(&bytes, 12)? != request.inode || u32_at(&bytes, 28)? != 2
                {
                    return Err(unsupported());
                }
                let metadata = u64_at(&bytes, 68)?.max(generation);
                let revision = u64_at(&bytes, 128)?.checked_add(1).ok_or(code::EOVERFLOW)?;
                for (offset, value) in [(68, metadata), (128, revision), (CTIME_OFFSET, request.ctime as u64)] {
                    set64(&mut bytes, offset, value);
                }
                for (offset, value) in [(ATIME_OFFSET, request.atime), (MTIME_OFFSET, request.mtime)] {
                    if let Some(value) = value {
                        set64(&mut bytes, offset, value as u64);
                    }
                }
                if request.truncate_birth.is_some() {
                    set64(&mut bytes, 52, 0);
                    set64(&mut bytes, 60, generation);
                }
                replace_edge(&mut row, inode_key, &bytes);
                inode = Some(bytes);
            }
            6 => return Err(unsupported()),
            _ => (),
        }
        manifest.extend_from_slice(&row, GFP_KERNEL)?;
    }
    if let Some(removed) = retirement {
        KBox::into_inner(removed).clear_content(&mut sb)?;
    }
    let sb_row = sb_row.ok_or_else(dirty)?;
    replace_edge(&mut manifest[sb_row..sb_row + ROW], sb_key, &sb);
    let inode = inode.ok_or_else(dirty)?;
    let entries = ((manifest.len() - wire::MANIFEST_HEADER) / ROW) as u64;
    set64(&mut manifest, 12, tx);
    set64(&mut manifest, 20, generation);
    set64(&mut manifest, 28, entries);
    let signed = successor(tx, generation, &sb, &manifest, [0; 32], secret)?;
    let digest = *blake3::hash(&signed).as_bytes();
    let mut graph = KVVec::new();
    for (bytes, key) in [
        (inode, inode_key), (sb, sb_key), (manifest, manifest_key),
        (signed, volume_keys_wire::semantic(&id, 1, generation, &digest, name_key)),
    ] {
        push(&mut graph, bytes, key)?;
    }
    Ok(graph)
}

#[inline(never)]
pub(super) fn recover(
    held: &VerifiedPoolRoot<'_>, row: usize, reference: Dataset, old: &wire::Commit,
    new: &wire::Commit, state: &envelope::Verified, secret: &[u8; 32], started: &mut bool,
) -> Result<bool> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let Some(first) = prepared.sequence.checked_sub(2 * FIXED) else {
        return Ok(false);
    };
    let id = reference.id;
    let objects = held.objects();
    // Distinguish the four-record inode update from a growth suffix. It
    // either leaves content alone or removes it. Reproduce the exact graph.
    let sb_key = metadata_key(id, &wire::superblock_name(new.transaction));
    if held.index.sequence(sb_key) != Some(first + 2) || new.manifest_entries > old.manifest_entries {
        return Ok(false);
    }
    let manifest = objects.read_receipted(
        metadata_key(id, &wire::manifest_name(new.transaction)), wire::MANIFEST_INLINE_BYTES,
    )?;
    let rows = manifest.get(wire::MANIFEST_HEADER..).ok_or_else(dirty)?;
    if rows.len() % ROW != 0 {
        return Err(dirty());
    }
    let mut changed = None;
    for edge in rows.chunks_exact(ROW) {
        let k = edge[4..36].try_into().map_err(|_| dirty())?;
        if edge[0] == 2 && held.index.sequence(k) == Some(first) {
            if changed.replace(read_edge(&objects, edge, 144)?).is_some() {
                return Err(dirty());
            }
        }
    }
    let Some(inode) = changed else { return Ok(false) };
    let number = u64_at(&inode, 12)?;
    let version = u64_at(&inode, 60)?;
    let truncate_birth = if version == new.generation && u64_at(&inode, 52)? == 0 {
        // A metadata-only edit retains the old data version, strictly
        // below a new native generation. Take birth from the old view.
        let (_, birth, _, _) = state.namespace.truncate_base(number)?;
        Some(birth)
    } else {
        if new.manifest_entries != old.manifest_entries {
            return Ok(false);
        }
        None
    };
    let request = Times {
        inode: number,
        atime: if truncate_birth.is_some() { None } else { Some(u64_at(&inode, ATIME_OFFSET)? as i64) },
        mtime: Some(u64_at(&inode, MTIME_OFFSET)? as i64),
        ctime: u64_at(&inode, CTIME_OFFSET)? as i64,
        truncate_birth,
    };
    // A field omitted in the request has the original signed value. Recovery
    // may replay the resolved value explicitly; the resulting bytes must match.
    let graph = plan(held, reference, old, state, &request, secret, Some(first))?;
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)?;
    Ok(true)
}
