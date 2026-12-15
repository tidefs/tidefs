// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Select a native whole-file checkpoint in the existing singleton Pool.
use super::{
    envelope::{self, metadata_key, u64_at},
    growth_map::{self, Map},
    namespace::{read_edge, u32_at, CTIME_OFFSET, MTIME_OFFSET},
    wire, write,
};
use crate::{
    blake3,
    ordinary::{
        dirty,
        object::Objects,
        pool_keys_wire,
        pool_root_wire::{self, Dataset},
        publish::{self, NewObject, ObjectRef},
        receipt::VerifiedPoolRoot,
        record_wire::{checksum64, name_key},
        unsupported,
    },
    volume_keys_wire,
};
use kernel::{error::code, prelude::*};

const FOLD_CHUNK_HEADER: usize = 44;
const FOLD_INODE_BYTES: usize = 144;
const FOLD_MAP_BYTES: usize = 172;
const FOLD_LAYOUT_BYTES: usize = 92;

pub(super) fn alloc(bytes: &[u8]) -> Result<KVVec<u8>> {
    let mut out = KVVec::new();
    out.extend_from_slice(bytes, GFP_KERNEL)?;
    Ok(out)
}

pub(super) fn push(graph: &mut KVVec<NewObject>, bytes: KVVec<u8>, key: [u8; 32]) -> Result<()> {
    graph.push(new_object(bytes, key), GFP_KERNEL)?;
    Ok(())
}

fn new_object(bytes: KVVec<u8>, key: [u8; 32]) -> NewObject {
    let digest = *blake3::hash(&bytes).as_bytes();
    NewObject { reference: ObjectRef { key, digest }, bytes }
}

pub(super) fn set64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

pub(super) fn replace_edge(row: &mut [u8], key: [u8; 32], bytes: &[u8]) {
    row[4..36].copy_from_slice(&key);
    set64(row, 36, checksum64(bytes));
}

pub(super) fn append_row(
    manifest: &mut KVVec<u8>,
    role: u16,
    key: [u8; 32],
    bytes: &[u8],
) -> Result<()> {
    let mut row = [0; wire::MANIFEST_ROW_BYTES];
    row[..2].copy_from_slice(&role.to_le_bytes());
    replace_edge(&mut row, key, bytes);
    manifest.extend_from_slice(&row, GFP_KERNEL)?;
    Ok(())
}

pub(super) fn extent_key(dataset: [u8; 16], bytes: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"tidefs:filesystem:immutable-extent-map:v1");
    hash.update(bytes);
    pool_keys_wire::scope_filesystem_key(dataset, *hash.finalize().as_bytes())
}

/// One inline, singly owned extent. It covers the whole non-sparse file.
/// Preserve its tracking row and use the fresh locator selected by the caller.
fn rewrite_extent(
    mut map: KVVec<u8>,
    inode: u64,
    root: &wire::Commit,
    tx: u64,
    generation: u64,
    locator: u64,
    data: &[u8],
) -> Result<KVVec<u8>> {
    const ENTRY: usize = 91;
    let size = data.len() as u64;
    if map.len() != FOLD_MAP_BYTES
        || !map.starts_with(b"VFSEMAP1")
        || u64_at(&map, 8)? != inode
        || u64_at(&map, 16)? == 0
        || u64_at(&map, 16)? > root.transaction
        || map[24..30] != *b"VXMP\x03\0"
        || u64_at(&map, 30)? != 2
        || u32_at(&map, 38)? != 1
        || u64_at(&map, 42)? != 1
        || u64_at(&map, 50)? != 0
        || u64_at(&map, 58)? != size
        || u32_at(&map, 66)? != 1
        || u32_at(&map, 70)? != 0
        || map[74..87] != *b"VXPM\x01\0\0VX11\x01\0"
        || u32_at(&map, 87)? != 1
        || u64_at(&map, ENTRY)? != 0
        || u64_at(&map, ENTRY + 8)? != size
        || map[ENTRY + 16] != 0
        || !matches!(map[ENTRY + 17], 0 | 8 | 16)
        || map[ENTRY + 66..] != [0; 15]
    {
        return Err(unsupported());
    }
    locator.checked_add(size).ok_or(code::EOVERFLOW)?;
    set64(&mut map, 16, tx);
    map[ENTRY + 17] = 8; // finalized ingest extent, as in Pool replay
    set64(&mut map, ENTRY + 18, locator);
    map[ENTRY + 26..ENTRY + 58].copy_from_slice(blake3::hash(data).as_bytes());
    set64(&mut map, ENTRY + 58, generation);
    Ok(map)
}

fn digest(domain: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(domain);
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

pub(super) fn successor(
    tx: u64,
    generation: u64,
    sb: &[u8],
    manifest: &[u8],
    intent_coverage: [u8; 32],
    key: &[u8; 32],
) -> Result<KVVec<u8>> {
    let mut next = wire::Commit {
        slot: tx % wire::FILESYSTEM_ROOT_SLOT_COUNT,
        transaction: tx,
        generation,
        next_inode: u64_at(sb, 12)?,
        inode_count: u64_at(sb, 28)?,
        superblock_checksum: checksum64(sb),
        manifest_checksum: checksum64(manifest),
        manifest_entries: u64_at(manifest, 28)?,
        authentication: None,
    };
    let mut auth = wire::Authentication {
        record_version: wire::ROOT_AUTHENTICATION_RECORD_VERSION,
        algorithm_suite: wire::ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID,
        policy_epoch: wire::ROOT_AUTHENTICATION_POLICY_EPOCH,
        superblock_digest: digest(wire::ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN, sb),
        manifest_digest: digest(wire::ROOT_AUTHENTICATION_MANIFEST_DOMAIN, manifest),
        intent_coverage,
        code: [0; 32],
    };
    let mut transcript = [0; wire::TRANSCRIPT_BYTES];
    let mut at = 0;
    next.transcript(&auth).feed(|part| {
        transcript[at..at + part.len()].copy_from_slice(part);
        at += part.len();
    });
    auth.code = *blake3::keyed_hash_one_chunk(key, &transcript[..at])
        .ok_or(code::EIO)?
        .as_bytes();
    next.authentication = Some(auth);
    let mut bytes = KVVec::from_elem(0, wire::AUTHENTICATED_COMMIT_BYTES, GFP_KERNEL)?;
    let mut at = 0;
    next.encode(|part| {
        bytes[at..at + part.len()].copy_from_slice(part);
        at += part.len();
    });
    Ok(bytes)
}

pub(super) fn set_file_version(bytes: &mut [u8], file: &write::CheckpointFile<'_>, generation: u64) -> Result<()> {
    if bytes.len() != FOLD_INODE_BYTES || u64_at(bytes, 12)? != file.inode || u64_at(bytes, 60)? != file.version {
        return Err(dirty());
    }
    let metadata = u64_at(bytes, 68)?.max(generation);
    let revision = u64_at(bytes, 128)?.saturating_add(1).max(1);
    set64(bytes, 60, generation);
    set64(bytes, 68, metadata);
    set64(bytes, MTIME_OFFSET, file.timestamp);
    set64(bytes, CTIME_OFFSET, file.timestamp);
    set64(bytes, 128, revision);
    Ok(())
}

/// The two callers use one extent, layout and chunk implementation. It edits
/// only their manifest rows. The caller must put the new chunk first so the
/// layout binds its exact placement birth.
#[inline(never)]
pub(super) fn content_edit(
    objects: &Objects<'_>, root: &wire::Commit, dataset: [u8; 16],
    sb: &[u8], manifest: &mut [u8], file: &write::CheckpointFile<'_>,
    tx: u64, generation: u64, birth: u64,
) -> Result<[NewObject; 3]> {
    let n = sb.len();
    if sb[n - 48..n - 24] != [0; 24] {
        return Err(unsupported());
    }
    let (inode, version, data) = (file.inode, file.version, file.bytes.as_slice());
    let layout_key = metadata_key(dataset, &wire::content_name(inode, generation));
    let chunk_key = metadata_key(dataset, &wire::chunk_name(inode, generation, 0));
    let old_layout = metadata_key(dataset, &wire::content_name(inode, version));
    let mut layout = None;
    for row in manifest[wire::MANIFEST_HEADER..].chunks_exact(wire::MANIFEST_ROW_BYTES) {
        if row[0] == 4 && row[4..36] == old_layout {
            layout = Some(read_edge(objects, row, FOLD_LAYOUT_BYTES)?);
        }
    }
    let mut layout = layout.ok_or_else(dirty)?;
    let size = data.len() as u64;
    if layout.len() != FOLD_LAYOUT_BYTES
        || !(layout.starts_with(&wire::CONTENT_MANIFEST_SPARSE_MAGIC)
            || layout.starts_with(&wire::CONTENT_MANIFEST_MAGIC))
        || u64_at(&layout, 44)? != 1
        || u64_at(&layout, 52)? != 0
        || u64_at(&layout, 28)? != size
        || u64::from(u32_at(&layout, 68)?) != size
    {
        return Err(unsupported());
    }
    let old_chunk = metadata_key(dataset, &wire::chunk_name(inode, u64_at(&layout, 60)?, 0));
    let mut chunk = KVVec::from_elem(0, FOLD_CHUNK_HEADER, GFP_KERNEL)?;
    chunk[..8].copy_from_slice(&wire::CONTENT_CHUNK_MAGIC);
    chunk[8..10].copy_from_slice(&wire::FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    set64(&mut chunk, 12, inode);
    set64(&mut chunk, 20, generation);
    set64(&mut chunk, 36, size);
    chunk.extend_from_slice(data, GFP_KERNEL)?;
    set64(&mut layout, 20, generation);
    set64(&mut layout, 60, generation);
    set64(&mut layout, 76, checksum64(&chunk));
    set64(&mut layout, 84, birth);
    let mut target_map = None;
    let mut locator = 1;
    let mut found = [false; 2];
    let rows = &mut manifest[wire::MANIFEST_HEADER..];
    for (i, row) in rows.chunks_exact_mut(wire::MANIFEST_ROW_BYTES).enumerate() {
        match row[0] {
            4 if row[4..36] == old_layout => {
                found[0] = true;
                replace_edge(row, layout_key, &layout);
            }
            5 if row[4..36] == old_chunk => {
                found[1] = true;
                replace_edge(row, chunk_key, &chunk);
            }
            6 => return Err(unsupported()),
            7 => {
                let bytes = read_edge(objects, row, growth_map::MAX_BYTES)?;
                if row[4..36] != extent_key(dataset, &bytes) {
                    return Err(dirty());
                }
                let map = Map::read(&bytes, root.transaction)?;
                locator = locator.max(map.end);
                if map.inode == inode {
                    if target_map.is_some() {
                        return Err(dirty());
                    }
                    target_map = Some((i, bytes));
                }
            }
            _ => {}
        }
    }
    if found != [true; 2] {
        return Err(unsupported());
    }
    // Keep every other row byte-for-byte, and allocate after all admitted
    // extent locators. The exact same graph shape is used for quote and fold.
    let (i, before) = target_map.ok_or_else(unsupported)?;
    let bytes = rewrite_extent(before, inode, root, tx, generation, locator, data)?;
    let key = extent_key(dataset, &bytes);
    let at = i * wire::MANIFEST_ROW_BYTES;
    replace_edge(&mut rows[at..at + wire::MANIFEST_ROW_BYTES], key, &bytes);
    Ok([new_object(chunk, chunk_key), new_object(bytes, key), new_object(layout, layout_key)])
}

#[inline(never)]
fn prepare(
    held: &VerifiedPoolRoot<'_>, root: &wire::Commit, dataset: [u8; 16],
    state: &envelope::Verified, file: &write::CheckpointFile<'_>,
    key: &[u8; 32], tx: u64, generation: u64, birth: u64,
) -> Result<KVVec<NewObject>> {
    let objects = held.objects();
    let mut manifest = alloc(&state.manifest)?;
    let mut sb = alloc(&state.superblock)?;
    let [chunk, map, layout] = content_edit(&objects, root, dataset, &sb, &mut manifest, file, tx, generation, birth)?;
    set64(&mut sb, 20, generation);
    set64(&mut manifest, 12, tx);
    set64(&mut manifest, 20, generation);
    let sb_key = metadata_key(dataset, &wire::superblock_name(tx));
    let manifest_key = metadata_key(dataset, &wire::manifest_name(tx));
    let inode_key = metadata_key(dataset, &wire::inode_name(tx, file.inode));
    let inode_row = state.namespace.inode_row(file.inode)?;
    let mut inode = None;
    for (i, row) in manifest[wire::MANIFEST_HEADER..].chunks_exact_mut(wire::MANIFEST_ROW_BYTES).enumerate() {
        match row[0] {
            1 => replace_edge(row, sb_key, &sb),
            2 if i == inode_row => {
                let mut bytes = read_edge(&objects, row, FOLD_INODE_BYTES)?;
                if !bytes.starts_with(&wire::INODE_MAGIC) {
                    return Err(dirty());
                }
                set_file_version(&mut bytes, file, generation)?;
                replace_edge(row, inode_key, &bytes);
                inode = Some(new_object(bytes, inode_key));
            }
            _ => {}
        }
    }
    let signed = successor(tx, generation, &sb, &manifest, file.intent_coverage, key)?;
    let digest = *blake3::hash(&signed).as_bytes();
    let mut result = KVVec::new();
    // Preserve the established full-sync staging order for exact repair.
    for object in [chunk, inode.ok_or_else(dirty)?, map, layout] {
        result.push(object, GFP_KERNEL)?;
    }
    push(&mut result, sb, sb_key)?;
    push(&mut result, manifest, manifest_key)?;
    push(&mut result, signed, volume_keys_wire::semantic(&dataset, 1, generation, &digest, name_key))?;
    Ok(result)
}

/// Headless import must understand the selected root before keeping custody.
/// For a prepared root, accept only the filesystem transition this carrier
/// can recover without a key at import time, not a prepared block write.
#[inline(never)]
pub(super) fn check_custody(held: &VerifiedPoolRoot<'_>) -> Result<()> {
    let old = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    let Some(prepared) = &held.prepared else {
        return Ok(());
    };
    let new = pool_root_wire::Root::decode(&prepared.bytes).map_err(|_| dirty())?;
    if old.dataset_roots.len() != new.dataset_roots.len() {
        return Err(unsupported());
    }
    let mut matched = false;
    for (i, (prior, next)) in old.datasets().zip(new.datasets()).enumerate() {
        if prior.encode() == next.encode() {
            continue;
        }
        if matched || prior.kind != 1 || next.kind != 1 {
            return Err(unsupported());
        }
        let (row, frontier) = old
            .singleton_dataset_offsets(i, prior.kind)
            .ok_or_else(unsupported)?;
        let (expected, _) = publish::successor_root(
            &held.bytes,
            row,
            frontier,
            prior,
            ObjectRef {
                key: next.key,
                digest: next.digest,
            },
            prepared.sequence,
        )?;
        if expected.as_slice() != prepared.bytes.as_slice() {
            return Err(unsupported());
        }
        matched = true;
    }
    if !matched {
        return Err(unsupported());
    }
    Ok(())
}

// Exactly one chunk, inode, allocator map, layout, superblock, manifest
// and semantic root. Recovery cannot infer a different graph from disk.
const OBJECTS: usize = 7;

#[inline(never)]
pub(super) fn recover(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    whole: &write::CheckpointFile<'_>,
    key: &[u8; 32],
    started: &mut bool,
) -> Result<()> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let first = prepared
        .sequence
        .checked_sub((2 * OBJECTS) as u64)
        .ok_or_else(dirty)?;
    let birth = prepared
        .placement
        .checked_sub(OBJECTS as u64)
        .filter(|&n| n > 0)
        .ok_or_else(dirty)?;
    let (graph, _) = plan_inner(
        held,
        reference,
        selected,
        state,
        whole,
        key,
        Some((first, birth)),
    )?
    .ok_or_else(unsupported)?;
    if graph.len() != OBJECTS {
        return Err(dirty());
    }
    verify_prepared_graph(held, row, reference, &graph)?;
    prepared.seal(held, started)
}

/// Bind every planned immutable object to the exact vacant prefix, staged
/// sequence and placement generation of the named filesystem's witness.
#[inline(never)]
pub(super) fn verify_prepared_graph(
    held: &VerifiedPoolRoot<'_>,
    row: usize,
    reference: Dataset,
    graph: &[NewObject],
) -> Result<()> {
    let prepared = held.prepared.as_ref().ok_or_else(dirty)?;
    let n = graph.len() as u64;
    let first = prepared.sequence.checked_sub(2 * n).ok_or_else(dirty)?;
    let birth = prepared
        .placement
        .checked_sub(n)
        .filter(|&n| n > 0)
        .ok_or_else(dirty)?;
    let old = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    let (row, frontier_row) = old
        .singleton_dataset_offsets(row, reference.kind)
        .ok_or_else(unsupported)?;
    let target = graph.last().ok_or_else(dirty)?.reference;
    let (next, _) = publish::successor_root(
        &held.bytes,
        row,
        frontier_row,
        reference,
        target,
        prepared.sequence,
    )?;
    if next.as_slice() != prepared.bytes.as_slice() {
        return Err(dirty());
    }
    let objects = held.objects();
    for (i, object) in graph.iter().enumerate() {
        let k = object.reference.key;
        let rk = pool_keys_wire::placement_receipt_key(k);
        let sequence = first + 2 * i as u64;
        if [k, rk]
            .into_iter()
            .any(|key| held.index.contains_before(key, first))
            || held.index.sequence(k) != Some(sequence)
            || held.index.sequence(rk) != Some(sequence + 1)
        {
            return Err(dirty());
        }
        let actual = objects.read_receipted_at(k, object.bytes.len(), Some(birth + i as u64))?;
        if actual.as_slice() != object.bytes.as_slice() {
            return Err(dirty());
        }
    }
    Ok(())
}

pub(super) fn plan(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    whole: &write::CheckpointFile<'_>,
    key: &[u8; 32],
) -> Result<Option<(KVVec<NewObject>, u64)>> {
    plan_inner(held, reference, selected, state, whole, key, None)
}

#[inline(never)]
fn plan_inner(
    held: &VerifiedPoolRoot<'_>,
    reference: Dataset,
    selected: &wire::Commit,
    state: &envelope::Verified,
    whole: &write::CheckpointFile<'_>,
    key: &[u8; 32],
    recovery: Option<(u64, u64)>,
) -> Result<Option<(KVVec<NewObject>, u64)>> {
    let root = pool_root_wire::Root::decode(&held.bytes).map_err(|_| dirty())?;
    // Keep existing queue indexes exactly as selected. This operation
    // neither consumes queued retirements nor queues replaced objects;
    // new object and receipt keys must be vacant in the shared publisher.
    if !state.inline || !root.reclaim_cursors.is_empty() || root.datasets().any(|r| r.kind == 3) {
        return Ok(None);
    }
    let generation = write::target_generation(selected, state.namespace.max_data_version())?;
    if generation != reference.generation.checked_add(1).ok_or(code::EOVERFLOW)? {
        return Ok(None);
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
    for _ in 0..SLOTS {
        let vacant = [
            metadata_key(reference.id, &wire::manifest_name(tx)),
            metadata_key(reference.id, &wire::superblock_name(tx)),
            metadata_key(reference.id, &wire::inode_name(tx, whole.inode)),
        ]
        .into_iter()
        .all(|key| {
            [key, pool_keys_wire::placement_receipt_key(key)]
                .into_iter()
                .all(|key| match recovery {
                    Some((before, _)) => !held.index.contains_before(key, before),
                    None => !held.index.contains(key),
                })
        });
        if vacant {
            let birth = match recovery {
                Some((_, birth)) => birth,
                None => held.reserved.checked_add(1).ok_or(code::EOVERFLOW)?,
            };
            let graph = match prepare(held, selected, reference.id, state, whole, key, tx, generation, birth) {
                Err(error) if error == unsupported() => return Ok(None),
                result => result?,
            };
            return Ok(Some((graph, birth)));
        }
        tx = tx.checked_add(SLOTS).ok_or(code::EOVERFLOW)?;
    }
    Err(code::ENOSPC)
}
