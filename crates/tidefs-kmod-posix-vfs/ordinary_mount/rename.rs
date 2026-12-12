// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One durable same-parent move of a regular inode, optionally replacing its last-link destination.
use super::{
    directory_edit::{self, Key},
    envelope::{self, metadata_key, u64_at},
    fold::{alloc, push, replace_edge, set64, successor, verify_prepared_graph},
    namespace::{read_edge, u32_at, CTIME_OFFSET, MTIME_OFFSET},
    unlink::{self, Retirement},
    wire, write,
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
use kernel::{error::code, prelude::*};

const FIXED: usize = 6;
const ROW: usize = wire::MANIFEST_ROW_BYTES;

pub(super) struct Rename<'a> {
    pub(super) parent: u64,
    pub(super) child: u64,
    pub(super) victim: u64,
    pub(super) from: &'a [u8],
    pub(super) to: &'a [u8],
    pub(super) stamp: i64,
}

pub(super) fn valid(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != b"."
        && name != b".."
        && !name.contains(&0)
        && !name.contains(&b'/')
        && core::str::from_utf8(name).is_ok()
}

#[inline(never)]
pub(super) fn plan(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Rename<'_>,
    key: &[u8; 32],
    before: Option<u64>,
) -> Result<KVVec<NewObject>> {
    if !valid(r.from) || !valid(r.to) || r.parent == r.child || r.from == r.to || r.child == 0 {
        return Err(code::EINVAL);
    }
    if state.namespace.lookup(r.parent, r.from)? != r.child {
        return Err(code::ENOENT);
    }
    if r.victim == r.child || r.victim == r.parent {
        return Err(unsupported());
    }
    if state.namespace.lookup(r.parent, r.to)? != r.victim {
        return Err(if r.victim == 0 { code::EEXIST } else { dirty() });
    }
    let pool = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    let generation = write::target_generation(selected, state.namespace.max_data_version())?;
    if !state.inline
        || !pool.reclaim_cursors.is_empty()
        || pool.datasets().any(|d| d.kind == 3)
        || generation != reference.generation.checked_add(1).ok_or(code::EOVERFLOW)?
    {
        return Err(unsupported());
    }
    let id = reference.id;
    const SLOTS: u64 = wire::FILESYSTEM_ROOT_SLOT_COUNT;
    if selected.slot != selected.transaction % SLOTS {
        return Err(dirty());
    }
    let lower = selected
        .transaction
        .checked_add(1)
        .ok_or(code::EOVERFLOW)?
        .max(generation);
    let slot = (selected.slot + 1) % SLOTS;
    let mut tx = lower
        .checked_add((slot + SLOTS - lower % SLOTS) % SLOTS)
        .ok_or(code::EOVERFLOW)?;
    let vacant = |k| {
        [k, pool_keys_wire::placement_receipt_key(k)]
            .into_iter()
            .all(|key| match before {
                Some(first) => !held.index.contains_before(key, first),
                None => !held.index.contains(key),
            })
    };
    let mut chosen = None;
    for _ in 0..SLOTS {
        let keys = [
            metadata_key(id, &wire::inode_name(tx, r.parent)),
            metadata_key(id, &wire::inode_name(tx, r.child)),
            metadata_key(id, &wire::directory_name(tx, r.parent)),
            metadata_key(id, &wire::superblock_name(tx)),
            metadata_key(id, &wire::manifest_name(tx)),
        ];
        if keys.iter().copied().all(vacant) {
            chosen = Some(keys);
            break;
        }
        tx = tx.checked_add(SLOTS).ok_or(code::EOVERFLOW)?;
    }
    let [pkey, ikey, dkey, skey, mkey] = chosen.ok_or(code::ENOSPC)?;
    let objects = held.objects();
    let mut sb = alloc(&state.superblock)?;
    let mut retirement = (r.victim != 0)
        .then(|| Retirement::new(held, id, r.victim, state))
        .transpose()?;
    let mut manifest = alloc(&state.manifest[..wire::MANIFEST_HEADER])?;
    let mut rows = &state.manifest[wire::MANIFEST_HEADER..];
    let mut parent = None;
    let mut source = None;
    let mut directory = None;
    let mut sb_index = None;
    let mut removed = false;
    while !rows.is_empty() {
        let (row, rest) = rows.split_at(ROW);
        rows = rest;
        let at = manifest.len();
        if let Some(retirement) = retirement.as_mut() {
            if retirement.drop_edge(&objects, row, id, selected.transaction)? {
                continue;
            }
        }
        match row[0] {
            1 => sb_index = Some(at),
            2 if parent.is_none() || source.is_none() || (r.victim != 0 && !removed) => {
                let bytes = read_edge(&objects, row, 128 * 1024)?;
                if bytes.starts_with(&wire::INODE_MAGIC) {
                    match u64_at(&bytes, 12)? {
                        n if n == r.parent => parent = Some((at, bytes)),
                        n if n == r.child => source = Some((at, bytes)),
                        n if n == r.victim => {
                            removed = true;
                            continue;
                        }
                        _ => (),
                    }
                }
            }
            3 if directory.is_none() => {
                let old = read_edge(&objects, row, wire::DIRECTORY_PAGE_MAX)?;
                if u64_at(&old, 12)? == r.parent {
                    let prior = directory_edit::page_edges(rows);
                    let edit = directory_edit::rename(
                        &old,
                        prior,
                        &objects,
                        id,
                        selected.transaction,
                        tx,
                        generation,
                        r.from,
                        r.to,
                        r.child,
                        r.victim,
                        vacant,
                    )?;
                    let mut edge = *<&[u8; ROW]>::try_from(row).map_err(|_| dirty())?;
                    replace_edge(&mut edge, dkey, &edit.root);
                    manifest.extend_from_slice(&edge, GFP_KERNEL)?;
                    manifest.extend_from_slice(&edit.edges, GFP_KERNEL)?;
                    rows = &rows[prior.len()..];
                    directory = Some(edit);
                    continue;
                }
            }
            6 => return Err(unsupported()),
            _ => (),
        }
        manifest.extend_from_slice(row, GFP_KERNEL)?;
    }
    if let Some(retirement) = retirement {
        if !removed {
            return Err(unsupported()); // a packed victim is outside this lane
        }
        retirement.remove_inode(&mut sb, selected.inode_count)?;
    }
    set64(&mut sb, 20, generation);
    let at = sb_index.ok_or_else(dirty)?;
    replace_edge(&mut manifest[at..at + ROW], skey, &sb);
    let (parent_idx, mut parent) = parent.ok_or_else(unsupported)?;
    let (source_idx, mut source) = source.ok_or_else(unsupported)?;
    if u32_at(&parent, 28)? != 1 || u32_at(&source, 28)? != 2 || u32_at(&source, 44)? != 1 {
        return Err(unsupported());
    }
    let changed = r
        .stamp
        .max((u64_at(&parent, MTIME_OFFSET)? as i64).saturating_add(1))
        .max((u64_at(&parent, CTIME_OFFSET)? as i64).saturating_add(1))
        .max((u64_at(&source, CTIME_OFFSET)? as i64).saturating_add(1)) as u64;
    for (i, bytes, k) in [
        (parent_idx, &mut parent, pkey),
        (source_idx, &mut source, ikey),
    ] {
        let rev = u64_at(bytes, 136)?.checked_add(1).ok_or(code::EOVERFLOW)?;
        set64(bytes, 68, generation);
        set64(bytes, 136, rev);
        set64(bytes, CTIME_OFFSET, changed);
        if i == parent_idx {
            set64(bytes, 60, generation);
            set64(bytes, MTIME_OFFSET, changed);
            if r.victim != 0 {
                let count = u64_at(bytes, 52)?.checked_sub(1).ok_or_else(dirty)?;
                set64(bytes, 52, count);
            }
        }
        replace_edge(&mut manifest[i..i + ROW], k, bytes);
    }
    let edit = directory.ok_or_else(dirty)?;
    if manifest.len() > wire::MANIFEST_INLINE_BYTES {
        return Err(unsupported());
    }
    let count = ((manifest.len() - wire::MANIFEST_HEADER) / ROW) as u64;
    for (at, v) in [(12, tx), (20, generation), (28, count)] {
        set64(&mut manifest, at, v);
    }
    let signed = successor(tx, generation, &sb, &manifest, key)?;
    let digest = *blake3::hash(&signed).as_bytes();
    let root_key = volume_keys_wire::semantic(&id, 1, generation, &digest, name_key);
    let mut graph = edit.pages;
    for (bytes, k) in [
        (parent, pkey),
        (source, ikey),
        (edit.root, dkey),
        (sb, skey),
        (manifest, mkey),
        (signed, root_key),
    ] {
        push(&mut graph, bytes, k)?;
    }
    Ok(graph)
}

// Two new inode rows and a parent table distinguish rename from growth and
// unlink. The distinctive suffix only classifies the witness;
// it cannot authorize its publication without the exact old-state plan.
#[inline(never)]
pub(super) fn recover(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    old: &wire::Commit,
    new: &wire::Commit,
    state: &envelope::Verified,
    key: &[u8; 32],
    started: &mut bool,
) -> Result<bool> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let Some(suffix) = prepared.sequence.checked_sub(2 * FIXED as u64) else {
        return Ok(false);
    };
    let id = reference.id;
    let objects = held.objects();
    let manifest = objects.read_receipted(
        metadata_key(id, &wire::manifest_name(new.transaction)),
        wire::MANIFEST_INLINE_BYTES,
    )?;
    let rows = manifest.get(wire::MANIFEST_HEADER..).ok_or_else(dirty)?;
    if rows.len() % ROW != 0 {
        return Err(dirty());
    }
    let mut table = None;
    let mut child = None;
    let mut parent_key = None;
    for (i, edge) in rows.chunks_exact(ROW).enumerate() {
        let k: Key = edge[4..36].try_into().map_err(|_| dirty())?;
        match (edge[0], held.index.sequence(k)) {
            (2, Some(seq)) if seq == suffix => parent_key = Some(k),
            (3, Some(seq)) if seq == suffix + 4 => {
                table = Some((
                    read_edge(&objects, edge, wire::DIRECTORY_PAGE_MAX)?,
                    (i + 1) * ROW,
                ));
            }
            (2, Some(seq)) if seq == suffix + 2 => child = Some(edge),
            _ => (),
        }
    }
    let Some((table, at)) = table else {
        return Ok(false);
    };
    let source = read_edge(&objects, child.ok_or_else(dirty)?, 144)?;
    let child = u64_at(&source, 12)?;
    let parent = u64_at(&table, 12)?;
    if parent_key != Some(metadata_key(id, &wire::inode_name(new.transaction, parent))) {
        return Ok(false);
    }
    let mut prior = None;
    for i in 0.. {
        let Some((target, _, entry)) = state.namespace.dirent(parent, i)? else {
            break;
        };
        if child == target && prior.replace(entry).is_some() {
            return Err(dirty());
        }
    }
    let (to, pages) = directory_edit::prepared_entry(
        &table,
        directory_edit::page_edges(&rows[at..]),
        &objects,
        id,
        new.transaction,
        child,
    )?;
    let first = suffix.checked_sub(2 * pages as u64).ok_or_else(dirty)?;
    let victim = state.namespace.lookup(parent, &to)?;
    if new.inode_count != old.inode_count {
        if victim == 0
            || unlink::cleared_inode(held, id, new.transaction, &state.superblock)? != victim
        {
            return Err(dirty());
        }
    } else if victim != 0 {
        return Err(dirty());
    }
    let r = Rename {
        parent,
        child,
        victim,
        from: prior.ok_or_else(dirty)?,
        to: &to,
        stamp: u64_at(&source, CTIME_OFFSET)? as i64,
    };
    let graph = plan(held, reference, old, state, &r, key, Some(first))?;
    if graph.len() != FIXED + pages {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)?;
    Ok(true)
}
