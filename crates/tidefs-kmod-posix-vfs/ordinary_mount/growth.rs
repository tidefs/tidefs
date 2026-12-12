// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! File growth for one contiguous small extent on the ordinary native mount.
use super::{
    envelope::{self, metadata_key, u64_at},
    fold::{
        alloc, append_row, extent_key, push, replace_edge, set64, successor, verify_prepared_graph,
    },
    namespace::{read_edge, u32_at, CTIME_OFFSET, MTIME_OFFSET},
    wire, write,
};
use crate::{
    blake3,
    ordinary::{
        dirty, pool_keys_wire,
        pool_root_wire::{self, Dataset},
        publish::NewObject,
        receipt::VerifiedPoolRoot,
        record_wire::{checksum64, name_key},
        unsupported,
    },
    volume_keys_wire,
};
use kernel::{error::code, prelude::*};

pub(super) const LIMIT: usize = 4096;
const GRAIN: u32 = 131_072;
const OBJECTS: usize = 7;
const EXTENT_ENTRY: usize = 91;

pub(super) struct Extend<'a> {
    pub(super) inode: u64,
    pub(super) offset: u64,
    pub(super) timestamp: u64,
    pub(super) bytes: &'a [u8],
}

fn map_bytes(
    inode: u64,
    tx: u64,
    generation: u64,
    locator: u64,
    contents: &[u8],
) -> Result<KVVec<u8>> {
    let mut map = KVVec::from_elem(0, EXTENT_ENTRY + 81, GFP_KERNEL)?;
    map[..8].copy_from_slice(b"VFSEMAP1");
    map[24..30].copy_from_slice(b"VXMP\x03\0");
    map[74..87].copy_from_slice(b"VXPM\x01\0\0VX11\x01\0");
    map[EXTENT_ENTRY + 17] = 8; // finalized ingest extent
    let size = contents.len() as u64;
    for (offset, number) in [
        (8, inode),
        (16, tx),
        (30, 2),
        (42, 1),
        (58, size),
        (EXTENT_ENTRY + 8, size),
        (EXTENT_ENTRY + 18, locator),
        (EXTENT_ENTRY + 58, generation),
    ] {
        set64(&mut map, offset, number);
    }
    for offset in [38, 66, 87] {
        map[offset..offset + 4].copy_from_slice(&1u32.to_le_bytes());
    }
    map[EXTENT_ENTRY + 26..EXTENT_ENTRY + 58].copy_from_slice(blake3::hash(contents).as_bytes());
    Ok(map)
}

/// Determine the locator floor from every admitted map, not only the target.
/// Refuse maps beyond the single inline, singly owned extent format.
fn prior_locator(map: &[u8], selected: &wire::Commit) -> Result<(u64, u64, u64)> {
    let at = EXTENT_ENTRY;
    let len = u64_at(map, at + 8)?;
    let start = u64_at(map, at + 18)?;
    if map.len() != at + 81
        || !map.starts_with(b"VFSEMAP1")
        || u64_at(map, 16)? == 0
        || u64_at(map, 16)? > selected.transaction
        || map[24..30] != *b"VXMP\x03\0"
        || u64_at(map, 30)? != 2
        || u32_at(map, 38)? != 1
        || u64_at(map, 42)? != 1
        || u64_at(map, 50)? != 0
        || u64_at(map, 58)? != len
        || u32_at(map, 66)? != 1
        || u32_at(map, 70)? != 0
        || map[74..87] != *b"VXPM\x01\0\0VX11\x01\0"
        || u32_at(map, 87)? != 1
        || u64_at(map, at)? != 0
        || map[at + 16] != 0
        || !matches!(map[at + 17], 0 | 8 | 16)
        || map[at + 66..] != [0; 15]
        || start == 0
        || len == 0
    {
        return Err(unsupported());
    }
    Ok((
        u64_at(map, 8)?,
        len,
        start.checked_add(len).ok_or_else(dirty)?,
    ))
}

#[inline(never)]
pub(super) fn plan(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Extend<'_>,
    key: &[u8; 32],
    recovery: Option<(u64, u64)>,
) -> Result<(KVVec<NewObject>, u64)> {
    let root = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    if !state.inline
        || !root.reclaim_cursors.is_empty()
        || root.datasets().any(|d| d.kind == 3)
        || r.bytes.is_empty()
        || r.timestamp > i64::MAX as u64
    {
        return Err(unsupported());
    }
    let (version, old, old_stamp) = state.namespace.growth_base(r.inode, r.offset, LIMIT)?;
    if old
        .len()
        .checked_add(r.bytes.len())
        .is_none_or(|n| n > LIMIT)
        || r.timestamp < old_stamp
    {
        return Err(unsupported());
    }
    let generation = write::target_generation(selected, state.namespace.max_data_version())?;
    if generation != reference.generation.checked_add(1).ok_or(code::EOVERFLOW)? {
        return Err(unsupported());
    }
    let birth = match recovery {
        Some((_, birth)) => birth,
        None => held.reserved.checked_add(1).ok_or(code::EOVERFLOW)?,
    };
    let id = reference.id;
    let old_layout = metadata_key(id, &wire::content_name(r.inode, version));
    let new_layout = metadata_key(id, &wire::content_name(r.inode, generation));
    let new_chunk = metadata_key(id, &wire::chunk_name(r.inode, generation, 0));
    let vacant = |k| {
        [k, pool_keys_wire::placement_receipt_key(k)]
            .into_iter()
            .all(|key| match recovery {
                Some((first, _)) => !held.index.contains_before(key, first),
                None => !held.index.contains(key),
            })
    };
    if !vacant(new_layout) || !vacant(new_chunk) {
        return Err(dirty());
    }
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
    let mut keys = None;
    for _ in 0..SLOTS {
        let names = [
            metadata_key(id, &wire::inode_name(tx, r.inode)),
            metadata_key(id, &wire::superblock_name(tx)),
            metadata_key(id, &wire::manifest_name(tx)),
        ];
        if names.into_iter().all(vacant) {
            keys = Some(names);
            break;
        }
        tx = tx.checked_add(SLOTS).ok_or(code::EOVERFLOW)?;
    }
    let [inode_key, sb_key, manifest_key] = keys.ok_or(code::ENOSPC)?;
    prepare(
        held,
        selected,
        state,
        r,
        key,
        Old {
            version,
            old,
            old_layout,
            new_layout,
            new_chunk,
            inode_key,
            sb_key,
            manifest_key,
            generation,
            tx,
            birth,
            id,
        },
    )
    .map(|objects| (objects, birth))
}

struct Old<'a> {
    version: u64,
    old: &'a [u8],
    old_layout: [u8; 32],
    new_layout: [u8; 32],
    new_chunk: [u8; 32],
    inode_key: [u8; 32],
    sb_key: [u8; 32],
    manifest_key: [u8; 32],
    generation: u64,
    tx: u64,
    birth: u64,
    id: [u8; 16],
}

#[inline(never)]
fn prepare(
    held: &VerifiedPoolRoot<'_>,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Extend<'_>,
    secret: &[u8; 32],
    o: Old<'_>,
) -> Result<KVVec<NewObject>> {
    let objects = held.objects();
    let mut chunk = KVVec::from_elem(0, 44, GFP_KERNEL)?;
    let size = (o.old.len() + r.bytes.len()) as u64;
    chunk[..8].copy_from_slice(&wire::CONTENT_CHUNK_MAGIC);
    chunk[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    for (offset, value) in [(12, r.inode), (20, o.generation), (36, size)] {
        set64(&mut chunk, offset, value);
    }
    chunk.extend_from_slice(o.old, GFP_KERNEL)?;
    chunk.extend_from_slice(r.bytes, GFP_KERNEL)?;
    let mut layout = KVVec::from_elem(0, 92, GFP_KERNEL)?;
    layout[..8].copy_from_slice(&wire::CONTENT_MANIFEST_SPARSE_MAGIC);
    layout[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    layout[10] = 1;
    layout[36..40].copy_from_slice(&GRAIN.to_le_bytes());
    layout[68..72].copy_from_slice(&(size as u32).to_le_bytes());
    for (offset, value) in [
        (12, r.inode),
        (20, o.generation),
        (28, size),
        (44, 1),
        (60, o.generation),
        (76, checksum64(&chunk)),
        (84, o.birth),
    ] {
        set64(&mut layout, offset, value);
    }
    let mut sb = alloc(&state.superblock)?;
    let tail = sb.len().checked_sub(76).ok_or_else(dirty)?;
    if sb[tail + 28..tail + 60] != [0; 32] || sb[tail + 68..] != [0; 8] {
        return Err(unsupported());
    }
    for offset in [tail + 12, tail + 20] {
        let total = u64_at(&sb, offset)?
            .checked_add(r.bytes.len() as u64)
            .ok_or(code::EOVERFLOW)?;
        set64(&mut sb, offset, total);
    }
    set64(&mut sb, 20, o.generation);
    let initial = o.old.is_empty();
    let mut manifest = alloc(&state.manifest[..wire::MANIFEST_HEADER])?;
    let mut inode = None;
    let mut locator = 1;
    let mut map_index = None;
    let mut sb_index = None;
    let mut old_chunk = None;
    let mut dropped_chunk = false;
    for row in state.manifest[wire::MANIFEST_HEADER..].chunks_exact(wire::MANIFEST_ROW_BYTES) {
        let k: [u8; 32] = row[4..36].try_into().map_err(|_| dirty())?;
        match row[0] {
            2 => {
                let mut bytes = read_edge(&objects, row, 128 * 1024)?;
                if bytes.starts_with(&wire::INODE_MAGIC) && u64_at(&bytes, 12)? == r.inode {
                    if inode.is_some() || bytes.len() != 144 || u64_at(&bytes, 60)? != o.version {
                        return Err(dirty());
                    }
                    if initial {
                        add_content(&mut manifest, &o, &layout, &chunk)?;
                    }
                    let metadata = u64_at(&bytes, 68)?.max(o.generation);
                    let rev = u64_at(&bytes, 128)?.checked_add(1).ok_or(code::EOVERFLOW)?;
                    for (at, value) in [
                        (52, size),
                        (60, o.generation),
                        (68, metadata),
                        (MTIME_OFFSET, r.timestamp),
                        (CTIME_OFFSET, r.timestamp),
                        (128, rev),
                    ] {
                        set64(&mut bytes, at, value);
                    }
                    append_row(&mut manifest, 2, o.inode_key, &bytes)?;
                    inode = Some(bytes);
                    continue;
                }
            }
            4 if k == o.old_layout => {
                if initial || old_chunk.is_some() {
                    return Err(dirty());
                }
                let prior = read_edge(&objects, row, 92)?;
                if prior.len() != 92 || u64_at(&prior, 44)? != 1 || u64_at(&prior, 52)? != 0 {
                    return Err(unsupported());
                }
                old_chunk = Some(metadata_key(
                    o.id,
                    &wire::chunk_name(r.inode, u64_at(&prior, 60)?, 0),
                ));
                add_content(&mut manifest, &o, &layout, &chunk)?;
                continue;
            }
            5 if Some(k) == old_chunk => {
                dropped_chunk = true;
                continue;
            }
            7 => {
                let prior = read_edge(&objects, row, 16 * 1024)?;
                if k != extent_key(o.id, &prior) {
                    return Err(dirty());
                }
                let (owner, len, end) = prior_locator(&prior, selected)?;
                locator = locator.max(end);
                if owner == r.inode {
                    if initial
                        || map_index.is_some()
                        || len != o.old.len() as u64
                        || prior[EXTENT_ENTRY + 26..EXTENT_ENTRY + 58]
                            != *blake3::hash(o.old).as_bytes()
                    {
                        return Err(unsupported());
                    }
                    map_index = Some(manifest.len());
                } else if initial && owner > r.inode && map_index.is_none() {
                    map_index = Some(manifest.len());
                    manifest.extend_from_slice(&[0; wire::MANIFEST_ROW_BYTES], GFP_KERNEL)?;
                }
            }
            1 => {
                if sb_index.is_some() {
                    return Err(dirty());
                }
                if initial && map_index.is_none() {
                    map_index = Some(manifest.len());
                    manifest.extend_from_slice(&[0; wire::MANIFEST_ROW_BYTES], GFP_KERNEL)?;
                }
                sb_index = Some(manifest.len());
            }
            6 => return Err(unsupported()),
            _ => (),
        }
        manifest.extend_from_slice(row, GFP_KERNEL)?;
    }
    if !initial && !dropped_chunk
        || initial && dropped_chunk
        || manifest.len() > wire::MANIFEST_INLINE_BYTES
    {
        return Err(unsupported());
    }
    let inode = inode.ok_or_else(dirty)?;
    let map_at = map_index.ok_or_else(unsupported)?;
    let sb_at = sb_index.ok_or_else(dirty)?;
    locator.checked_add(size).ok_or(code::EOVERFLOW)?;
    let map = map_bytes(r.inode, o.tx, o.generation, locator, &chunk[44..])?;
    let map_key = extent_key(o.id, &map);
    manifest[map_at..map_at + 2].copy_from_slice(&7u16.to_le_bytes());
    replace_edge(
        &mut manifest[map_at..][..wire::MANIFEST_ROW_BYTES],
        map_key,
        &map,
    );
    replace_edge(
        &mut manifest[sb_at..][..wire::MANIFEST_ROW_BYTES],
        o.sb_key,
        &sb,
    );
    let count = (manifest.len() - wire::MANIFEST_HEADER) / wire::MANIFEST_ROW_BYTES;
    if count as u64 != selected.manifest_entries + if initial { 3 } else { 0 } {
        return Err(dirty());
    }
    for (at, value) in [(12, o.tx), (20, o.generation), (28, count as u64)] {
        set64(&mut manifest, at, value);
    }
    let signed = successor(o.tx, o.generation, &sb, &manifest, secret)?;
    let digest = *blake3::hash(&signed).as_bytes();
    let mut result = KVVec::new();
    for (bytes, key) in [
        (chunk, o.new_chunk),
        (inode, o.inode_key),
        (map, map_key),
        (layout, o.new_layout),
        (sb, o.sb_key),
        (manifest, o.manifest_key),
        (
            signed,
            volume_keys_wire::semantic(&o.id, 1, o.generation, &digest, name_key),
        ),
    ] {
        push(&mut result, bytes, key)?;
    }
    Ok(result)
}

fn add_content(manifest: &mut KVVec<u8>, o: &Old<'_>, layout: &[u8], chunk: &[u8]) -> Result<()> {
    append_row(manifest, 4, o.new_layout, layout)?;
    append_row(manifest, 5, o.new_chunk, chunk)
}

#[inline(never)]
pub(super) fn recover(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    selected: &wire::Commit,
    next: &wire::Commit,
    state: &envelope::Verified,
    key: &[u8; 32],
    started: &mut bool,
) -> Result<()> {
    let p = held.prepared.as_ref().ok_or_else(dirty)?;
    let first = p
        .sequence
        .checked_sub(2 * OBJECTS as u64)
        .ok_or_else(dirty)?;
    let birth = p
        .placement
        .checked_sub(OBJECTS as u64)
        .filter(|n| *n != 0)
        .ok_or_else(dirty)?;
    let id = reference.id;
    let objects = held.objects();
    let manifest = objects.read_receipted(
        metadata_key(id, &wire::manifest_name(next.transaction)),
        wire::MANIFEST_INLINE_BYTES,
    )?;
    let mut staged = None;
    for edge in manifest
        .get(wire::MANIFEST_HEADER..)
        .ok_or_else(dirty)?
        .chunks_exact(wire::MANIFEST_ROW_BYTES)
    {
        let k = edge[4..36].try_into().map_err(|_| dirty())?;
        if edge[0] == 5 && held.index.sequence(k) == Some(first) {
            if staged.is_some() {
                return Err(dirty());
            }
            staged = Some(read_edge(&objects, edge, 44 + LIMIT)?);
        }
    }
    let chunk = staged.ok_or_else(dirty)?;
    let inode = u64_at(&chunk, 12)?;
    let old_size = state.namespace.size(inode)?;
    let (_, old, _) = state.namespace.growth_base(inode, old_size, LIMIT)?;
    let data = chunk.get(44..).ok_or_else(dirty)?;
    if !data.starts_with(old) || data.len() <= old.len() {
        return Err(dirty());
    }
    let staged_inode = objects.read_receipted(
        metadata_key(id, &wire::inode_name(next.transaction, inode)),
        144,
    )?;
    let req = Extend {
        inode,
        offset: old_size,
        timestamp: u64_at(&staged_inode, MTIME_OFFSET)?,
        bytes: &data[old.len()..],
    };
    let (graph, _) = plan(
        held,
        reference,
        selected,
        state,
        &req,
        key,
        Some((first, birth)),
    )?;
    verify_prepared_graph(held, row, reference, &graph)?;
    p.seal(held, started)
}
