// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Append to a dense ordinary native file without rewriting full chunks.
use super::{
    content::File,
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
use kernel::{error::code, prelude::*};

const GRAIN: u64 = 131_072; // TIDEFS_ORDINARY_GROW_MAX in the Linux adapter
const LIMIT: usize = GRAIN as usize;
const FIXED_OBJECTS: usize = 6;
const LAYOUT_HEADER: usize = 52;
const CHUNK_ROW: usize = 40;
const CHUNK_HEADER: usize = 44;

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
    let data = last.bytes.get(last.payload..).ok_or_else(dirty)?;
    if last.start != offset / GRAIN * GRAIN || data.len() as u64 != offset % GRAIN {
        return Err(unsupported());
    }
    Ok(data)
}

fn chunk(inode: u64, generation: u64, index: u64, prev: &[u8], append: &[u8]) -> Result<KVVec<u8>> {
    let mut bytes = KVVec::from_elem(0, CHUNK_HEADER, GFP_KERNEL)?;
    bytes[..8].copy_from_slice(&wire::CONTENT_CHUNK_MAGIC);
    bytes[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    for (offset, value) in [
        (12, inode),
        (20, generation),
        (28, index),
        (36, (prev.len() + append.len()) as u64),
    ] {
        set64(&mut bytes, offset, value);
    }
    bytes.extend_from_slice(prev, GFP_KERNEL)?;
    bytes.extend_from_slice(append, GFP_KERNEL)?;
    Ok(bytes)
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
    let root = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    if !state.inline
        || !root.reclaim_cursors.is_empty()
        || root.datasets().any(|d| d.kind == 3)
        || r.bytes.is_empty()
        || r.timestamp > i64::MAX as u64
    {
        return Err(unsupported());
    }
    let (version, file, old_stamp) = state.namespace.growth_base(r.inode, r.offset)?;
    if r.bytes.len() > LIMIT || r.timestamp < old_stamp {
        return Err(unsupported());
    }
    let size = r
        .offset
        .checked_add(r.bytes.len() as u64)
        .filter(|&n| n <= i64::MAX as u64)
        .ok_or(code::EOVERFLOW)?;
    let stable = usize::try_from(r.offset / GRAIN).map_err(|_| unsupported())?;
    let old_count = usize::try_from(r.offset.div_ceil(GRAIN)).map_err(|_| unsupported())?;
    if file.len() != old_count {
        return Err(unsupported()); // sparse predecessor
    }
    let prev = tail(file, r.offset)?;
    let split = r.bytes.len().min(GRAIN as usize - prev.len());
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
    let index = stable as u64;
    let mut chunks = KVVec::new();
    for (i, old_data, next_data) in [
        (index, prev, &r.bytes[..split]),
        (index + 1, &[][..], &r.bytes[split..]),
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
            chunk(r.inode, generation, i, old_data, next_data)?,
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
) -> Result<(KVVec<u8>, Option<[u8; 32]>)> {
    let count = o.stable + chunks.len();
    let stop = LAYOUT_HEADER + o.stable * CHUNK_ROW;
    let mut layout = KVVec::from_elem(0, LAYOUT_HEADER + count * CHUNK_ROW, GFP_KERNEL)?;
    let mut drop = None;
    if let Some(old) = old {
        if !old.starts_with(&wire::CONTENT_MANIFEST_SPARSE_MAGIC)
            || u32_at(old, 36)? != GRAIN as u32
            || old.len() != LAYOUT_HEADER + o.file.len() * CHUNK_ROW
            || u64_at(old, 44)? != o.file.len() as u64
        {
            return Err(unsupported());
        }
        // Namespace admission already verified the full payload, version, and
        // placement for each row. Reject holes or misalignment before reusing it.
        for (i, row) in old[LAYOUT_HEADER..].chunks_exact(CHUNK_ROW).enumerate() {
            let index = u64_at(row, 0)?;
            let version = u64_at(row, 8)?;
            if index != i as u64 || version == 0 || o.file[i].start != index * GRAIN {
                return Err(unsupported());
            }
            if i == o.stable {
                drop = Some(chunk_key(o.id, r.inode, version, index));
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
            (at, (o.stable + i) as u64),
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
    let initial = r.offset == 0;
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
    let last_stable = if o.stable > 0 {
        let at = LAYOUT_HEADER + (o.stable - 1) * CHUNK_ROW;
        Some(chunk_key(
            o.id,
            r.inode,
            u64_at(&layout, at + 8)?,
            (o.stable - 1) as u64,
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
        let total = u64_at(&sb, offset)?
            .checked_add(r.bytes.len() as u64)
            .ok_or(code::EOVERFLOW)?;
        set64(&mut sb, offset, total);
    }
    set64(&mut sb, 20, o.generation);
    let mut manifest = alloc(&state.manifest[..wire::MANIFEST_HEADER])?;
    let mut inode = None;
    let mut locator = 1;
    let mut map_index = None;
    let mut sb_index = None;
    let mut old_map = None;
    let mut dropped_chunk = false;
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
            5 if Some(k) == drop => {
                dropped_chunk = true;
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
                        let data = &extent.bytes[extent.payload..];
                        if u64_at(entry, 0)? != extent.start
                            || u64_at(entry, 8)? != data.len() as u64
                            || (n == o.stable && entry[26..58] != *blake3::hash(data).as_bytes())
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
        || dropped_chunk != drop.is_some()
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
            - u64::from(dropped_chunk)
    {
        return Err(dirty());
    }
    for (at, value) in [(12, o.tx), (20, o.generation), (28, count as u64)] {
        set64(&mut manifest, at, value);
    }
    let signed = successor(o.tx, o.generation, &sb, &manifest, secret)?;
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

fn staged_chunk(held: &VerifiedPoolRoot<'_>, manifest: &[u8], sequence: u64) -> Result<KVVec<u8>> {
    for edge in manifest
        .get(wire::MANIFEST_HEADER..)
        .ok_or_else(dirty)?
        .chunks_exact(wire::MANIFEST_ROW_BYTES)
    {
        let k = edge[4..36].try_into().map_err(|_| dirty())?;
        if edge[0] == 5 && held.index.sequence(k) == Some(sequence) {
            return read_edge(&held.objects(), edge, CHUNK_HEADER + GRAIN as usize);
        }
    }
    Err(dirty())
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
    // The last staged chunk always precedes the fixed suffix. Its index
    // and the selected EOF distinguish the one- and two-chunk plans.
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
    let last = staged_chunk(held, &manifest, last_seq)?;
    let inode = u64_at(&last, 12)?;
    let old_size = state.namespace.size(inode)?;
    let (_, file, _) = state.namespace.growth_base(inode, old_size)?;
    let prev = tail(file, old_size)?;
    let index = old_size / GRAIN;
    let last_index = u64_at(&last, 28)?;
    let first = match last_index.checked_sub(index) {
        Some(0) => last_seq,
        Some(1) if !prev.is_empty() => last_seq.checked_sub(2).ok_or_else(dirty)?,
        _ => return Err(dirty()),
    };
    let earlier = if last_seq != first {
        Some(staged_chunk(held, &manifest, first)?)
    } else {
        None
    };
    let data = earlier
        .as_deref()
        .unwrap_or(&last)
        .get(CHUNK_HEADER..)
        .ok_or_else(dirty)?;
    let stored = data
        .strip_prefix(prev)
        .filter(|n| !n.is_empty())
        .ok_or_else(dirty)?;
    let mut append = alloc(stored)?;
    if earlier.is_some() {
        append.extend_from_slice(last.get(CHUNK_HEADER..).ok_or_else(dirty)?, GFP_KERNEL)?;
    }
    if append.len() > LIMIT {
        return Err(dirty());
    }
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
        offset: old_size,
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
