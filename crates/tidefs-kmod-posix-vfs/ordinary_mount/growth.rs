// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Edit native file length or populate the first sparse grains.
use super::{
    content::{Extent, File},
    envelope::{self, metadata_key, u64_at},
    fold::{
        alloc, append_row, extent_key, push, replace_edge, set64, successor, verify_prepared_graph,
    },
    growth_map::{self, Map},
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
use kernel::{error::code, prelude::*, rbtree::{RBTree, RBTreeNode}};

const GRAIN: u64 = 131_072; // TIDEFS_ORDINARY_GROW_MAX in the Linux adapter
const LIMIT: usize = GRAIN as usize;
const FIXED_OBJECTS: usize = 6;
const LAYOUT_HEADER: usize = 52;
const CHUNK_ROW: usize = 40;
const CHUNK_HEADER: usize = 44;

pub(super) struct Resize {
    pub(super) inode: u64,
    pub(super) birth: u64,
    pub(super) eof: u64,
    pub(super) timestamp: i64,
}

pub(super) struct Extend<'a> {
    pub(super) inode: u64,
    pub(super) offset: u64,
    pub(super) timestamp: u64,
    pub(super) bytes: &'a [u8],
}

fn tail(file: &File, offset: u64) -> Result<&[u8]> {
    if offset % GRAIN == 0 {
        return Ok(&[]);
    }
    let last = file.last().ok_or_else(unsupported)?;
    let data = last.resident()?;
    if last.start != offset / GRAIN * GRAIN || data.len() as u64 != offset % GRAIN {
        return Err(unsupported());
    }
    Ok(data)
}

// Classify against actual verified rows, not their ordinal in the layout.
// A partial row at the prior EOF must be padded during growth, but when
// EOF lies in a hole all existing rows remain unchanged.
fn resize_rows(file: &File, prior: u64, eof: u64) -> Result<(usize, Option<&Extent>)> {
    let cut = prior.min(eof);
    let mut keep = file.partition_point(|extent| extent.start < cut);
    let Some(last) = keep.checked_sub(1).and_then(|i| file.get(i)) else {
        return Ok((keep, None));
    };
    let len = last.len as u64;
    let end = last.start.checked_add(len).ok_or_else(dirty)?;
    if end > prior || len == 0 || len > GRAIN || last.start % GRAIN != 0 {
        return Err(unsupported());
    }
    let replace = end > cut || (eof > prior && end == prior && len < GRAIN);
    if replace { keep -= 1; }
    Ok((keep, replace.then_some(last)))
}

fn fill_hole_row(len: usize, start: usize, bytes: &[u8]) -> Result<KVVec<u8>> {
    let mut row = KVVec::from_elem(0, len, GFP_KERNEL)?;
    let end = start.checked_add(bytes.len()).ok_or(code::EOVERFLOW)?;
    row.get_mut(start..end).ok_or_else(dirty)?.copy_from_slice(bytes);
    Ok(row)
}

fn extent_bytes(file: &[Extent]) -> Result<u64> {
    file.iter().try_fold(0u64, |sum, extent| {
        sum.checked_add(extent.len as u64).ok_or(code::EOVERFLOW)
    })
}

fn resized_boundary_len(row: &Extent, eof: u64) -> u64 {
    (eof - row.start).min(GRAIN)
}

pub(super) fn resize_blocks(file: &File, prior: u64, eof: u64) -> Result<u64> {
    let (keep, boundary) = resize_rows(file, prior, eof)?;
    let boundary_blocks = boundary.map_or(0, |row| resized_boundary_len(row, eof).div_ceil(512));
    file[..keep].iter().try_fold(boundary_blocks, |sum, extent| {
        sum.checked_add((extent.len as u64).div_ceil(512)).ok_or(code::EOVERFLOW)
    })
}

fn chunk_key(id: [u8; 16], inode: u64, version: u64, index: u64) -> [u8; 32] {
    metadata_key(id, &wire::chunk_name(inode, version, index))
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
    plan_edit(held, reference, selected, state, r, None, key, recovery)
}

#[inline(never)]
pub(super) fn resize(
    held: &VerifiedPoolRoot<'_>, reference: Dataset, selected: &wire::Commit,
    state: &envelope::Verified, r: &Resize, key: &[u8; 32], recovery: Option<(u64, u64)>,
) -> Result<(KVVec<NewObject>, u64)> {
    let (attr, birth, _, _) = state.namespace.truncate_base(r.inode)?;
    if birth != r.birth || attr.size() == 0 || r.eof == 0 || r.eof == attr.size() {
        return Err(unsupported());
    }
    let edit = Extend { inode: r.inode, offset: attr.size(), timestamp: r.timestamp as u64, bytes: &[] };
    plan_edit(held, reference, selected, state, &edit, Some(r.eof), key, recovery)
}

#[inline(never)]
fn plan_edit(
    held: &VerifiedPoolRoot<'_>, reference: Dataset, selected: &wire::Commit,
    state: &envelope::Verified, r: &Extend<'_>, resize_to: Option<u64>,
    key: &[u8; 32], recovery: Option<(u64, u64)>,
) -> Result<(KVVec<NewObject>, u64)> {
    let root = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    if !state.inline
        || !root.reclaim_cursors.is_empty()
        || root.datasets().any(|d| d.kind == 3)
        || (resize_to.is_none() && (r.bytes.is_empty() || r.timestamp > i64::MAX as u64))
    {
        return Err(unsupported());
    }
    let (version, file, old_stamp) = state.namespace.named_growth_base(r.inode, r.offset)?;
    let prior = state.namespace.size(r.inode)?;
    let hole_write = resize_to.is_none() && prior != 0 && file.is_empty();
    let sparse_start = resize_to.is_none() && prior == 0 && r.offset != 0;
    if resize_to.is_none() && (r.bytes.len() > LIMIT || r.timestamp < old_stamp) {
        return Err(unsupported());
    }
    let size = if let Some(eof) = resize_to { eof } else {
        r.offset.checked_add(r.bytes.len() as u64).filter(|&n| n <= i64::MAX as u64)
            .ok_or(code::EOVERFLOW)?.max(prior)
    };
    let pad;
    let left;
    let right;
    let (stable, index, first, second) = if resize_to.is_some() {
        let (keep, boundary) = resize_rows(file, prior, size)?;
        let (index, first) = if let Some(extent) = boundary {
            let len = resized_boundary_len(extent, size) as usize;
            let data = extent.resident()?;
            if data.len() != extent.len { return Err(dirty()); }
            let parts = if size < prior {
                (&[][..], data.get(..len).ok_or_else(dirty)?)
            } else {
                let add = len.checked_sub(data.len()).filter(|&n| n != 0).ok_or_else(dirty)?;
                pad = KVVec::from_elem(0, add, GFP_KERNEL)?;
                (data, &pad[..])
            };
            (extent.start / GRAIN, parts)
        } else {
            // No chunk accompanies a cut inside a hole or an unbacked extension.
            (0, (&[][..], &[][..]))
        };
        (keep, index, first, (&[][..], &[][..]))
    } else if hole_write {
        let index = r.offset / GRAIN;
        let start = index * GRAIN;
        let head = (r.offset - start) as usize;
        let split = r.bytes.len().min(LIMIT - head);
        left = fill_hole_row((size - start).min(GRAIN) as usize, head, &r.bytes[..split])?;
        right = if split < r.bytes.len() {
            fill_hole_row((size - start - GRAIN).min(GRAIN) as usize, 0, &r.bytes[split..])?
        } else {
            KVVec::new()
        };
        (0, index, (&[][..], &left[..]), (&[][..], &right[..]))
    } else {
        let stable = usize::try_from(prior / GRAIN).map_err(|_| unsupported())?;
        if file.len() as u64 != prior.div_ceil(GRAIN) {
            return Err(unsupported()); // sparse nonempty append stays outside this lane
        }
        let prev = if sparse_start {
            pad = KVVec::from_elem(0, (r.offset % GRAIN) as usize, GFP_KERNEL)?;
            &pad[..]
        } else {
            tail(file, r.offset)?
        };
        let split = r.bytes.len().min(GRAIN as usize - prev.len());
        (stable, r.offset / GRAIN, (prev, &r.bytes[..split]), (&[][..], &r.bytes[split..]))
    };
    let (stored, retained_bytes) = if resize_to.is_some() {
        let bytes = extent_bytes(&file[..stable])?
            .checked_add((first.0.len() + first.1.len()) as u64)
            .ok_or(code::EOVERFLOW)?;
        (extent_bytes(file)?, bytes)
    } else if hole_write {
        (0, (first.1.len() + second.1.len()) as u64)
    } else if sparse_start {
        (0, (first.0.len() + r.bytes.len()) as u64)
    } else {
        // The dense append contract already establishes these totals.
        (prior, size)
    };
    let generation = write::target_generation(selected, state.namespace.max_data_version())?;
    if generation != reference.generation.checked_add(1).ok_or(code::EOVERFLOW)? {
        return Err(unsupported());
    }
    let birth = match recovery {
        Some((_, birth)) => birth,
        None => held.first_placement_generation()?,
    };
    let id = reference.id;
    let old_layout = metadata_key(id, &wire::content_name(r.inode, version));
    let new_layout = metadata_key(id, &wire::content_name(r.inode, generation));
    let vacant = |k| {
        [k, pool_keys_wire::placement_receipt_key(k)]
            .into_iter()
            .all(|key| match recovery {
                Some((first, _)) => !held.index.contains_before(key, first),
                None => !held.index.contains(key),
            })
    };
    if !vacant(new_layout) {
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
    let mut chunks = KVVec::new();
    for (i, old_data, next_data) in [
        (index, first.0, first.1),
        (index + 1, second.0, second.1),
    ] {
        if next_data.is_empty() {
            continue;
        }
        let k = chunk_key(id, r.inode, generation, i);
        if !vacant(k) {
            return Err(dirty());
        }
        push(
            &mut chunks,
            super::content::raw_chunk(r.inode, generation, i, old_data, next_data)?,
            k,
        )?;
    }
    prepare(
        held,
        selected,
        state,
        r,
        key,
        chunks,
        Plan {
            version,
            file,
            size,
            prior_size: prior,
            stored,
            retained_bytes,
            stable,
            old_layout,
            new_layout,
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

struct Plan<'a> {
    version: u64,
    file: &'a File,
    size: u64,
    prior_size: u64,
    stored: u64,
    retained_bytes: u64,
    stable: usize,
    old_layout: [u8; 32],
    new_layout: [u8; 32],
    inode_key: [u8; 32],
    sb_key: [u8; 32],
    manifest_key: [u8; 32],
    generation: u64,
    tx: u64,
    birth: u64,
    id: [u8; 16],
}

fn layout(
    old: Option<&[u8]>,
    r: &Extend<'_>,
    o: &Plan<'_>,
    chunks: &[NewObject],
) -> Result<(KVVec<u8>, RBTree<[u8; 32], ()>)> {
    let count = o.stable + chunks.len();
    let stop = LAYOUT_HEADER + o.stable * CHUNK_ROW;
    let mut layout = KVVec::from_elem(0, LAYOUT_HEADER + count * CHUNK_ROW, GFP_KERNEL)?;
    let mut drop = RBTree::new();
    if let Some(old) = old {
        if !old.starts_with(&wire::CONTENT_MANIFEST_SPARSE_MAGIC)
            || u32_at(old, 36)? != GRAIN as u32
            || old.len() != LAYOUT_HEADER + o.file.len() * CHUNK_ROW
            || u64_at(old, 44)? != o.file.len() as u64
        {
            return Err(unsupported());
        }
        // The layout lists materialized rows only. Namespace admission
        // verifies their ordering and content; preserve their actual indices.
        for (i, row) in old[LAYOUT_HEADER..].chunks_exact(CHUNK_ROW).enumerate() {
            let index = u64_at(row, 0)?;
            let version = u64_at(row, 8)?;
            if version == 0 || index.checked_mul(GRAIN) != Some(o.file[i].start) {
                return Err(unsupported());
            }
            if i >= o.stable {
                let key = chunk_key(o.id, r.inode, version, index);
                drop.insert(RBTreeNode::new(key, (), GFP_KERNEL)?);
            }
        }
        layout[LAYOUT_HEADER..stop].copy_from_slice(&old[LAYOUT_HEADER..stop]);
    } else if o.stable != 0 {
        return Err(dirty());
    }
    layout[..8].copy_from_slice(&wire::CONTENT_MANIFEST_SPARSE_MAGIC);
    layout[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    layout[10] = 1;
    layout[36..40].copy_from_slice(&(GRAIN as u32).to_le_bytes());
    for (at, value) in [
        (12, r.inode),
        (20, o.generation),
        (28, o.size),
        (44, count as u64),
    ] {
        set64(&mut layout, at, value);
    }
    for (i, data) in chunks.iter().enumerate() {
        let at = stop + i * CHUNK_ROW;
        layout[at + 16..at + 20].copy_from_slice(&(u64_at(&data.bytes, 36)? as u32).to_le_bytes());
        for (at, value) in [
            (at, u64_at(&data.bytes, 28)?),
            (at + 8, o.generation),
            (at + 24, checksum64(&data.bytes)),
            (
                at + 32,
                o.birth.checked_add(i as u64).ok_or(code::EOVERFLOW)?,
            ),
        ] {
            set64(&mut layout, at, value);
        }
    }
    Ok((layout, drop))
}

#[inline(never)]
fn prepare(
    held: &VerifiedPoolRoot<'_>,
    selected: &wire::Commit,
    state: &envelope::Verified,
    r: &Extend<'_>,
    secret: &[u8; 32],
    mut graph: KVVec<NewObject>,
    o: Plan<'_>,
) -> Result<KVVec<NewObject>> {
    let objects = held.objects();
    let initial = o.prior_size == 0;
    let mut prior = None;
    if !initial {
        let edge = state.manifest[wire::MANIFEST_HEADER..]
            .chunks_exact(wire::MANIFEST_ROW_BYTES)
            .find(|row| row[0] == 4 && row[4..36] == o.old_layout)
            .ok_or_else(dirty)?;
        prior = Some(read_edge(
            &objects,
            edge,
            LAYOUT_HEADER + o.file.len() * CHUNK_ROW,
        )?);
    }
    let (layout, drop) = layout(prior.as_deref(), r, &o, &graph)?;
    let dropped = drop.iter().count();
    let last_stable = if o.stable > 0 {
        let at = LAYOUT_HEADER + (o.stable - 1) * CHUNK_ROW;
        Some(chunk_key(
            o.id,
            r.inode,
            u64_at(&layout, at + 8)?,
            u64_at(&layout, at)?,
        ))
    } else {
        None
    };
    let mut sb = alloc(&state.superblock)?;
    let tail = sb.len().checked_sub(76).ok_or_else(dirty)?;
    if sb[tail + 28..tail + 60] != [0; 32] || sb[tail + 68..] != [0; 8] {
        return Err(unsupported());
    }
    for offset in [tail + 12, tail + 20] {
        let total = u64_at(&sb, offset)?;
        let total = if o.retained_bytes < o.stored {
            total.checked_sub(o.stored - o.retained_bytes).ok_or_else(dirty)?
        } else {
            total.checked_add(o.retained_bytes - o.stored).ok_or(code::EOVERFLOW)?
        };
        set64(&mut sb, offset, total);
    }
    set64(&mut sb, 20, o.generation);
    let mut manifest = alloc(&state.manifest[..wire::MANIFEST_HEADER])?;
    let mut inode = None;
    let mut locator = 1;
    let mut map_index = None;
    let mut sb_index = None;
    let mut old_map = None;
    let mut dropped_chunks = 0;
    let mut staged_chunks = false;
    let inode_row = state.namespace.inode_row(r.inode)?;
    for (i, row) in state.manifest[wire::MANIFEST_HEADER..]
        .chunks_exact(wire::MANIFEST_ROW_BYTES)
        .enumerate()
    {
        let k: [u8; 32] = row[4..36].try_into().map_err(|_| dirty())?;
        match row[0] {
            2 if i == inode_row => {
                let mut bytes = read_edge(&objects, row, 128 * 1024)?;
                if bytes.starts_with(&wire::INODE_MAGIC) && u64_at(&bytes, 12)? == r.inode {
                    if inode.is_some() || bytes.len() != 144 || u64_at(&bytes, 60)? != o.version {
                        return Err(dirty());
                    }
                    if initial {
                        append_row(&mut manifest, 4, o.new_layout, &layout)?;
                        add_chunks(&mut manifest, &graph)?;
                        staged_chunks = true;
                    }
                    let metadata = u64_at(&bytes, 68)?.max(o.generation);
                    let rev = u64_at(&bytes, 128)?.checked_add(1).ok_or(code::EOVERFLOW)?;
                    for (at, value) in [
                        (52, o.size),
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
                if initial {
                    return Err(dirty());
                }
                append_row(&mut manifest, 4, o.new_layout, &layout)?;
                if last_stable.is_none() {
                    add_chunks(&mut manifest, &graph)?;
                    staged_chunks = true;
                }
                continue;
            }
            5 if Some(k) == last_stable => {
                manifest.extend_from_slice(row, GFP_KERNEL)?;
                add_chunks(&mut manifest, &graph)?;
                staged_chunks = true;
                continue;
            }
            5 if drop.get(&k).is_some() => {
                dropped_chunks += 1;
                continue;
            }
            7 => {
                let bytes = read_edge(&objects, row, growth_map::MAX_BYTES)?;
                if k != extent_key(o.id, &bytes) {
                    return Err(dirty());
                }
                let map = Map::read(&bytes, selected.transaction)?;
                locator = locator.max(map.end);
                if map.inode == r.inode {
                    if initial || map_index.is_some() || map.count != o.file.len() {
                        return Err(unsupported());
                    }
                    for (n, extent) in o.file.iter().enumerate() {
                        let entry = map.entry(n);
                        if u64_at(entry, 0)? != extent.start
                            || u64_at(entry, 8)? != extent.len as u64
                            || (n == o.stable && !graph.is_empty()
                                && entry[26..58] != *blake3::hash(extent.resident()?).as_bytes())
                        {
                            return Err(unsupported());
                        }
                    }
                    map_index = Some(manifest.len());
                    old_map = Some(bytes);
                } else if initial && map.inode > r.inode && map_index.is_none() {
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
    if !staged_chunks
        || dropped_chunks != dropped
        || manifest.len() > wire::MANIFEST_INLINE_BYTES
    {
        return Err(unsupported());
    }
    let inode = inode.ok_or_else(dirty)?;
    let map_at = map_index.ok_or_else(unsupported)?;
    let sb_at = sb_index.ok_or_else(dirty)?;
    let before = old_map
        .as_deref()
        .map(|m| Map::read(m, selected.transaction))
        .transpose()?;
    let mut staged = KVVec::new();
    for data in &*graph {
        let index = u64_at(&data.bytes, 28)?;
        let data = &data.bytes[CHUNK_HEADER..];
        staged.push(
            growth_map::record(index * GRAIN, locator, o.generation, data),
            GFP_KERNEL,
        )?;
        locator = locator
            .checked_add(data.len() as u64)
            .ok_or(code::EOVERFLOW)?;
    }
    let map = growth_map::encode(r.inode, o.tx, before.as_ref(), o.stable, &staged)?;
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
    if count as u64
        != selected.manifest_entries + (if initial { 2 } else { 0 }) + graph.len() as u64
            - dropped_chunks as u64
    {
        return Err(dirty());
    }
    for (at, value) in [(12, o.tx), (20, o.generation), (28, count as u64)] {
        set64(&mut manifest, at, value);
    }
    let signed = successor(o.tx, o.generation, &sb, &manifest, [0; 32], secret)?;
    let digest = *blake3::hash(&signed).as_bytes();
    for (bytes, key) in [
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
        push(&mut graph, bytes, key)?;
    }
    Ok(graph)
}

fn add_chunks(manifest: &mut KVVec<u8>, chunks: &[NewObject]) -> Result<()> {
    for chunk in chunks {
        append_row(manifest, 5, chunk.reference.key, &chunk.bytes)?;
    }
    Ok(())
}

fn staged_chunk(held: &VerifiedPoolRoot<'_>, manifest: &[u8], sequence: u64) -> Result<Option<KVVec<u8>>> {
    for edge in manifest
        .get(wire::MANIFEST_HEADER..)
        .ok_or_else(dirty)?
        .chunks_exact(wire::MANIFEST_ROW_BYTES)
    {
        let k = edge[4..36].try_into().map_err(|_| dirty())?;
        if edge[0] == 5 && held.index.sequence(k) == Some(sequence) {
            return read_edge(&held.objects(), edge, CHUNK_HEADER + GRAIN as usize).map(Some);
        }
    }
    Ok(None)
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
    // An optional final data record immediately precedes the fixed suffix.
    // Dense append must reach the staged EOF; sparse extension need not.
    let last_seq = p
        .sequence
        .checked_sub(2 * (1 + FIXED_OBJECTS) as u64)
        .ok_or_else(dirty)?;
    let id = reference.id;
    let objects = held.objects();
    let manifest = objects.read_receipted(
        metadata_key(id, &wire::manifest_name(next.transaction)),
        wire::MANIFEST_INLINE_BYTES,
    )?;
    let last = match staged_chunk(held, &manifest, last_seq)? {
        Some(chunk) if u64_at(&chunk, 20)? == next.generation => Some(chunk),
        _ => None,
    };
    if recover_resize(held, row, reference, selected, next, state, key, started, &manifest, last.as_deref())? {
        return Ok(());
    }
    let last = last.ok_or_else(dirty)?;
    let inode = u64_at(&last, 12)?;
    let old_size = state.namespace.size(inode)?;
    let (_, file, _) = state.namespace.growth_base(inode, old_size)?;
    if old_size != 0 && file.is_empty() {
        return recover_hole_write(held, row, reference, selected, next, state, key, started,
                                  &manifest, &last, last_seq, inode, old_size);
    }
    let prev = tail(file, old_size)?;
    let last_index = u64_at(&last, 28)?;
    let earlier_seq = last_seq.checked_sub(2).ok_or_else(dirty)?;
    let earlier = if old_size == 0 {
        // Unlike a dense append, the first index need not equal old_size/GRAIN.
        match staged_chunk(held, &manifest, earlier_seq)? {
            Some(chunk) if u64_at(&chunk, 20)? == next.generation => {
                if u64_at(&chunk, 12)? != inode || u64_at(&chunk, 28)?.checked_add(1) != Some(last_index)
                    || chunk.len() != CHUNK_HEADER + LIMIT
                {
                    return Err(dirty());
                }
                Some(chunk)
            }
            _ => None,
        }
    } else {
        match last_index.checked_sub(old_size / GRAIN) {
            Some(0) => None,
            Some(1) if !prev.is_empty() => Some(staged_chunk(held, &manifest, earlier_seq)?.ok_or_else(dirty)?),
            _ => return Err(dirty()),
        }
    };
    let first = if earlier.is_some() { earlier_seq } else { last_seq };
    let data = earlier
        .as_deref()
        .unwrap_or(&last)
        .get(CHUNK_HEADER..)
        .ok_or_else(dirty)?;
    let stored = data
        .strip_prefix(prev)
        .filter(|n| !n.is_empty())
        .ok_or_else(dirty)?;
    let final_bytes = if earlier.is_some() { last.get(CHUNK_HEADER..).ok_or_else(dirty)? } else { &[] };
    let skip = (stored.len() + final_bytes.len()).saturating_sub(LIMIT);
    let offset = if old_size == 0 {
        // The syscall need not be reconstructed. Drop only the minimum
        // padding needed to replay at most one write and recheck the graph.
        if skip >= stored.len() || skip >= LIMIT || stored[..skip].iter().any(|&b| b != 0) {
            return Err(dirty());
        }
        u64_at(earlier.as_deref().unwrap_or(&last), 28)?
            .checked_mul(GRAIN)
            .and_then(|start| start.checked_add(skip as u64))
            .ok_or_else(dirty)?
    } else {
        if skip != 0 { return Err(dirty()); }
        old_size
    };
    let mut append = alloc(&stored[skip..])?;
    append.extend_from_slice(final_bytes, GFP_KERNEL)?;
    let birth = p
        .placement
        .checked_sub((p.sequence - first) / 2)
        .filter(|&n| n > 0)
        .ok_or_else(dirty)?;
    let staged_inode = objects.read_receipted(
        metadata_key(id, &wire::inode_name(next.transaction, inode)),
        144,
    )?;
    let req = Extend {
        inode,
        offset,
        timestamp: u64_at(&staged_inode, MTIME_OFFSET)?,
        bytes: &append,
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

// Only a selected all-hole predecessor reaches this path. The reconstructed
// write must cover all nonzero bytes, both sides of any grain crossing, and
// the last new byte if the write extended EOF.
#[inline(never)]
fn recover_hole_write(
    held: &VerifiedPoolRoot<'_>, row: usize, reference: Dataset, selected: &wire::Commit,
    next: &wire::Commit, state: &envelope::Verified, key: &[u8; 32], started: &mut bool,
    manifest: &[u8], last: &[u8], last_seq: u64, inode: u64, old_size: u64,
) -> Result<()> {
    let p = held.prepared.as_ref().ok_or_else(dirty)?;
    let staged_inode = held.objects().read_receipted(
        metadata_key(reference.id, &wire::inode_name(next.transaction, inode)), 144,
    )?;
    let eof = u64_at(&staged_inode, 52)?;
    if eof < old_size || eof > i64::MAX as u64 { return Err(dirty()); }
    let first_seq = last_seq.checked_sub(2).ok_or_else(dirty)?;
    let earlier = match staged_chunk(held, manifest, first_seq)? {
        Some(chunk) if u64_at(&chunk, 20)? == next.generation => Some(chunk),
        _ => None,
    };
    let last_index = u64_at(last, 28)?;
    let checked = |chunk: &[u8], index: u64| -> Result<()> {
        let start = index.checked_mul(GRAIN).filter(|&x| x < eof).ok_or_else(dirty)?;
        let len = (eof - start).min(GRAIN);
        if u64_at(chunk, 12)? != inode || u64_at(chunk, 28)? != index
            || u64_at(chunk, 36)? != len || chunk.len() != CHUNK_HEADER + len as usize
        {
            return Err(dirty());
        }
        Ok(())
    };
    checked(last, last_index)?;
    let (index, first, a, b) = if let Some(chunk) = &earlier {
        let index = last_index.checked_sub(1).ok_or_else(dirty)?;
        checked(chunk, index)?;
        (index, first_seq, &chunk[CHUNK_HEADER..], &last[CHUNK_HEADER..])
    } else {
        (last_index, last_seq, &last[CHUNK_HEADER..], &[][..])
    };
    let base = index * GRAIN;
    let len = a.len() + b.len();
    let mut start = len;
    let mut end = 0;
    for (i, &byte) in Iterator::chain(a.iter(), b).enumerate() {
        if byte != 0 {
            start = start.min(i);
            end = i + 1;
        }
    }
    if !b.is_empty() {
        start = start.min(a.len() - 1);
        end = end.max(a.len() + 1);
    }
    if eof > old_size {
        if base.checked_add(len as u64) != Some(eof) { return Err(dirty()); }
        start = start.min(len - 1);
        end = len;
    }
    if end == 0 { (start, end) = (0, 1); }
    if end - start > LIMIT { return Err(dirty()); }
    let mut bytes = alloc(&a[start.min(a.len())..end.min(a.len())])?;
    bytes.extend_from_slice(&b[start.saturating_sub(a.len())..end.saturating_sub(a.len())], GFP_KERNEL)?;
    let birth = p.placement.checked_sub((p.sequence - first) / 2)
        .filter(|&x| x != 0).ok_or_else(dirty)?;
    let request = Extend {
        inode, offset: base + start as u64, timestamp: u64_at(&staged_inode, MTIME_OFFSET)?, bytes: &bytes,
    };
    let (graph, _) = plan(held, reference, selected, state, &request, key, Some((first, birth)))?;
    verify_prepared_graph(held, row, reference, &graph)?;
    p.seal(held, started)
}

#[inline(never)]
fn recover_resize(
    held: &VerifiedPoolRoot<'_>, row: usize, reference: Dataset, selected: &wire::Commit,
    next: &wire::Commit, state: &envelope::Verified, key: &[u8; 32], started: &mut bool,
    manifest: &[u8], last: Option<&[u8]>,
) -> Result<bool> {
    let p = held.prepared.as_ref().ok_or_else(dirty)?;
    let inode_seq = p.sequence.checked_sub(2 * FIXED_OBJECTS as u64).ok_or_else(dirty)?;
    let objects = held.objects();
    let rows = manifest.get(wire::MANIFEST_HEADER..).ok_or_else(dirty)?;
    let mut edit = None;
    for edge in rows.chunks_exact(wire::MANIFEST_ROW_BYTES) {
        if edge[0] != 2 || held.index.sequence(edge[4..36].try_into().map_err(|_| dirty())?) != Some(inode_seq) {
            continue;
        }
        let data = read_edge(&objects, edge, 144)?;
        let inode = u64_at(&data, 12)?;
        let eof = u64_at(&data, 52)?;
        let prior = state.namespace.size(inode)?;
        if eof == 0 || eof == prior || u64_at(&data, 60)? != next.generation {
            return Ok(false);
        }
        let (_, birth, _, file) = state.namespace.truncate_base(inode)?;
        if prior == 0 { return Ok(false); } // ordinary append can start empty
        let (_, boundary) = resize_rows(file, prior, eof)?;
        if eof > prior {
            if let Some(chunk) = last {
                if u64_at(chunk, 12)? != inode { return Err(dirty()); }
                let Some(extent) = boundary else { return Ok(false); };
                // A zero pad can also be produced by dense append. Treat it
                // as resize only when it is the exact expected padded row.
                let pad_at = CHUNK_HEADER + extent.len;
                if u64_at(chunk, 28)? != extent.start / GRAIN
                    || u64_at(chunk, 36)? != resized_boundary_len(extent, eof)
                    || !chunk.get(pad_at..).is_some_and(|tail| tail.iter().all(|&b| b == 0))
                {
                    return Ok(false);
                }
            }
        }
        if last.is_some() != boundary.is_some() || edit.is_some() { return Err(dirty()); }
        edit = Some((Resize { inode, birth, eof, timestamp: u64_at(&data, MTIME_OFFSET)? as i64 }, boundary.is_some()));
    }
    let Some((edit, boundary)) = edit else { return Ok(false); };
    let first = inode_seq.checked_sub(if boundary { 2 } else { 0 }).ok_or_else(dirty)?;
    let birth = p.placement.checked_sub((p.sequence - first) / 2).filter(|&x| x != 0).ok_or_else(dirty)?;
    let (graph, _) = resize(held, reference, selected, state, &edit, key, Some((first, birth)))?;
    verify_prepared_graph(held, row, reference, &graph)?;
    p.seal(held, started)?;
    Ok(true)
}
