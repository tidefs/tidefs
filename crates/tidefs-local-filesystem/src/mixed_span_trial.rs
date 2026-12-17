// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Offline carrier experiments. This decoder is not in the product build.

use std::fs::{File, OpenOptions};
use std::ops::Range;
use std::os::unix::fs::FileExt;

use tidefs_local_object_store::pool::{ReplacementDependencyReader, ReplacementReadCredit};
use tidefs_local_object_store::{checksum64, DeviceIoClass, ObjectKey, Pool, StoreOptions};
use tidefs_pool_runtime::ROOT_DATASET_ID;
use tidefs_types_vfs_core::InodeId;

use crate::content::ContentOverlayPatch;
use crate::encoding::{chunk_wire_len, decode_content_chunk_frame, decode_content_manifest,
    encode_content_chunk, encode_content_manifest_sparse, root_authentication_digest};
use crate::object_keys::FilesystemObjectKeyspace;
use crate::records::{ContentChunkRef, ContentLayout, ContentManifestObject, SmallMapBirth};
use crate::types::{InodeRecord, TransactionManifestEntry, TransactionManifestObjectRole};
use crate::{ContentCompressionAlgorithm, ContentCompressionPolicy, FileSystemError, LocalFileSystem,
    RecoveryPolicy, Result, RootAuthenticationKey};

const UNIT: usize = 4096;
const UNITS: usize = 32;
const SPAN: usize = UNIT * UNITS;

#[derive(Clone, Copy)]
struct Unit {
    frame: u8,
    source: u8,
}

// A checked table has one row per immutable frame, ordered by first use.
// This carrier covers dense data only. Hole and grant semantics stay out of it.
pub(super) struct Span {
    frames: Vec<ContentChunkRef>,
    units: [Unit; UNITS],
}

fn invalid(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

impl Span {
    fn new(frames: Vec<ContentChunkRef>, units: [Unit; UNITS], index: u64) -> Result<Self> {
        if !(1..=UNITS).contains(&frames.len()) {
            return Err(invalid("mixed frame table size"));
        }
        for (i, row) in frames.iter().enumerate() {
            if row.chunk_index != index || row.data_version == 0 || row.small_map_birth.is_none()
                || row.placement_receipt_generation == 0 || row.len as usize > SPAN
                || row.len == 0 || row.len as usize % UNIT != 0
                || frames[..i].iter().any(|prior| prior.data_version == row.data_version)
            {
                return Err(invalid("invalid or duplicate mixed frame"));
            }
        }
        let mut next = 0;
        for Unit { frame, source } in units {
            let index = usize::from(frame);
            let row = frames.get(index).ok_or_else(|| invalid("mixed frame index out of bounds"))?;
            if index > next || (usize::from(source) + 1) * UNIT > row.len as usize {
                return Err(invalid("invalid mixed frame order or source offset"));
            }
            next += usize::from(index == next);
        }
        if next != frames.len() {
            return Err(invalid("unused mixed frame"));
        }
        Ok(Self { frames, units })
    }

    pub(super) fn dependencies(&self, keys: FilesystemObjectKeyspace, inode: InodeId) -> impl Iterator<Item = ObjectKey> + '_ {
        self.frames.iter().map(move |row| keys.content_chunk(inode, row.data_version, row.chunk_index))
    }

    fn read_units(&self, pool: &Pool, keys: FilesystemObjectKeyspace, inode: InodeId,
        range: Range<usize>, credit: &mut ReplacementReadCredit,
    ) -> Result<Vec<u8>> {
        let units = self.units.get(range).ok_or_else(|| invalid("mixed read exceeds one span"))?;
        let mut needed = [false; UNITS];
        for unit in units {
            needed[usize::from(unit.frame)] = true;
        }
        let mut output = vec![0; units.len() * UNIT];
        let mut reader = pool.replacement_dependency_reader(credit);
        let admitted = self.checked_frames(pool, keys, inode, &needed, &mut reader, |i, payload| {
            for (dst, unit) in output.chunks_exact_mut(UNIT).zip(units) {
                if usize::from(unit.frame) == i {
                    let start = usize::from(unit.source) * UNIT;
                    dst.copy_from_slice(&payload[start..start + UNIT]);
                }
            }
        })?;
        if !admitted { return Err(invalid("mixed read exceeds admitted credit")); }
        Ok(output)
    }

    fn checked_frames(&self, pool: &Pool, keys: FilesystemObjectKeyspace, inode: InodeId,
        needed: &[bool; UNITS], reader: &mut ReplacementDependencyReader<'_>, mut use_frame: impl FnMut(usize, &[u8]),
    ) -> Result<bool> {
        let mut quotes = Vec::new();
        let (mut reads, mut bytes) = (0_u64, 0_u64);
        for (i, key) in self.dependencies(keys, inode).enumerate() {
            if !needed[i] { continue; }
            let row = &self.frames[i];
            let birth = row.small_map_birth.expect("checked span");
            let coordinates = (birth.member, birth.topology, birth.payload_sequence, birth.receipt_sequence);
            if birth.pool != pool.pool_guid() || pool.raw_receipt_identity(DeviceIoClass::Data, key)
                .map(|pair| pair.stable_coordinates()) != Some(coordinates)
            {
                return Err(invalid("mixed frame birth changed"));
            }
            let len = chunk_wire_len(u64::from(row.len));
            let quote = pool.quote_raw_dependency_read(key, len).filter(|quote| quote.payload_len() == len)
                .ok_or_else(|| invalid("mixed frame length or raw pair unavailable"))?;
            reads = reads.checked_add(quote.credit().reads).ok_or_else(|| invalid("mixed read count overflow"))?;
            bytes = bytes.checked_add(quote.credit().bytes).ok_or_else(|| invalid("mixed read bytes overflow"))?;
            quotes.push((i, quote));
        }
        let balance = reader.remaining();
        if balance.reads < reads || balance.bytes < bytes { return Ok(false); }
        for (i, quote) in quotes {
            let row = &self.frames[i];
            let (wire, receipt) = reader.read(&quote)?
                .ok_or_else(|| invalid("cannot verify mixed raw frame"))?;
            let birth = row.small_map_birth.expect("checked span");
            if receipt.generation != row.placement_receipt_generation || receipt.payload_digest != birth.digest
                || checksum64(&wire) != row.checksum
            {
                return Err(invalid("mixed frame receipt or digest changed"));
            }
            let checked = decode_content_chunk_frame(&wire)?;
            if checked.algorithm != ContentCompressionAlgorithm::None || checked.inode_id != inode
                || checked.data_version != row.data_version || checked.chunk_index != row.chunk_index
                || checked.payload.len() != row.len as usize
            {
                return Err(invalid("mixed content frame disagrees with map"));
            }
            use_frame(i, checked.payload);
        }
        Ok(true)
    }
}

const POINTER_MAGIC: &[u8; 8] = b"VFSMSPT1";
const SPAN_MAGIC: &[u8; 8] = b"VFSMSPN1";
pub(super) const POINTER_LEN: usize = POINTER_MAGIC.len() + 32;
const UNIT_BYTES: usize = 2 * UNITS;
const MAP_PREFIX: usize = SPAN_MAGIC.len() + UNIT_BYTES;
const MIN_MAP_LEN: usize = MAP_PREFIX + crate::encoding::SMALL_MAP_WIRE_BYTES as usize;
const ROW_BYTES: usize = 128;
const MAX_MAP_LEN: usize = MIN_MAP_LEN + (UNITS - 2) * ROW_BYTES;

fn map_len_allowed(len: usize) -> bool {
    (MIN_MAP_LEN..=MAX_MAP_LEN).contains(&len) && (len - MIN_MAP_LEN) % ROW_BYTES == 0
}

// The ordinary content key remains the way to find the pointer. The signed
// transaction names the additional digest-derived key, not just a checksum.
fn map_key(keys: FilesystemObjectKeyspace, map: &[u8]) -> ObjectKey {
    keys.scope(ObjectKey::from_bytes32(root_authentication_digest(b"tidefs:trial:dense-mixed-span:v1\0", map).as_bytes32()))
}

pub(super) fn encode_candidate(keys: FilesystemObjectKeyspace, inode: &InodeRecord,
    retained: &ContentChunkRef, new: tidefs_local_object_store::pool::RawDependencyBirth,
) -> (Vec<u8>, Vec<u8>) {
    Span::dense(retained.clone()).encode_edit(keys, inode, 1, new)
}

/// An aligned full-unit patch does not need the overwritten bytes. The
/// frames that survive still need strict verification at the seal.
pub(super) struct PatchPlan<'a> {
    source: &'a Span,
    inode: &'a InodeRecord,
    unit: usize,
    bytes: &'a [u8],
}

impl PatchPlan<'_> {
    pub(super) fn leaf(&self) -> Result<Vec<u8>> {
        encode_content_chunk(self.inode, 0, self.bytes, &ContentCompressionPolicy::off())
    }

    pub(super) fn encode(
        &self, keys: FilesystemObjectKeyspace, birth: tidefs_local_object_store::pool::RawDependencyBirth,
    ) -> (Vec<u8>, Vec<u8>) {
        self.source.encode_edit(keys, self.inode, self.unit, birth)
    }

    /// Candidate removed from this file's next live map, not authority to
    /// delete it. Snapshot and transfer reachability are checked separately.
    pub(super) fn removed_from_live(&self, keys: FilesystemObjectKeyspace) -> Option<ObjectKey> {
        let overwritten = self.source.units[self.unit].frame;
        let survives = self.source.units.iter().enumerate()
            .any(|(i, unit)| i != self.unit && unit.frame == overwritten);
        let row = &self.source.frames[usize::from(overwritten)];
        (!survives).then(|| keys.content_chunk(self.inode.inode_id, row.data_version, row.chunk_index))
    }
}

impl Span {
    pub(super) fn plan_patch<'a>(
        &'a self, old: &InodeRecord, next: &'a InodeRecord, patches: &[ContentOverlayPatch<'a>],
    ) -> Option<PatchPlan<'a>> {
        let [patch] = patches else { return None; };
        let offset = usize::try_from(patch.offset).ok()?;
        if old.kind() != tidefs_types_vfs_core::NodeKind::File
            || next.kind() != old.kind() || old.inode_id != next.inode_id
            || old.size != SPAN as u64 || next.size != old.size
            || old.data_version >= next.data_version
            || self.frames.iter().any(|frame| frame.data_version > old.data_version)
            || patch.bytes.len() != UNIT || offset >= SPAN || offset % UNIT != 0
        {
            return None;
        }
        Some(PatchPlan { source: self, inode: next, unit: offset / UNIT, bytes: patch.bytes })
    }

    pub(super) fn dense(row: ContentChunkRef) -> Self {
        let units = std::array::from_fn(|i| Unit { frame: 0, source: i as u8 });
        Self::new(vec![row], units, 0).expect("validated dense predecessor")
    }

    fn encode_edit(&self, keys: FilesystemObjectKeyspace, inode: &InodeRecord,
        pos: usize, new: tidefs_local_object_store::pool::RawDependencyBirth,
    ) -> (Vec<u8>, Vec<u8>) {
        assert!(pos < UNITS);
        let fresh = ContentChunkRef {
            chunk_index: 0, data_version: inode.data_version, len: UNIT as u32,
            checksum: new.payload_checksum, placement_receipt_generation: new.receipt_generation,
            small_map_birth: Some(SmallMapBirth { pool: self.frames[0].small_map_birth.unwrap().pool,
                member: new.member, topology: new.topology, payload_sequence: new.payload_sequence,
                receipt_sequence: new.receipt_sequence, digest: new.payload_digest }),
        };
        let mut frames = Vec::with_capacity(self.frames.len() + 1);
        let mut index = [None; UNITS];
        let units = std::array::from_fn(|i| {
            if i == pos {
                let slot = frames.len();
                frames.push(fresh.clone());
                Unit { frame: slot as u8, source: 0 }
            } else {
                let old = self.units[i];
                let slot = index[usize::from(old.frame)].get_or_insert_with(|| {
                    let slot = frames.len();
                    frames.push(self.frames[usize::from(old.frame)].clone());
                    slot
                });
                Unit { frame: *slot as u8, source: old.source }
            }
        });
        Self { frames, units }.encode(keys, inode)
    }

    fn encode(&self, keys: FilesystemObjectKeyspace, inode: &InodeRecord) -> (Vec<u8>, Vec<u8>) {
        let mut map = Vec::new();
        map.extend_from_slice(SPAN_MAGIC);
        for Unit { frame, source } in self.units {
            map.extend_from_slice(&[frame, source]);
        }
        map.extend(encode_content_manifest_sparse(&ContentManifestObject {
            inode_id: inode.inode_id, file_size: inode.size, data_version: inode.data_version,
            chunk_size: SPAN as u32, chunks: self.frames.clone(),
        }));
        let mut pointer = POINTER_MAGIC.to_vec();
        pointer.extend_from_slice(map_key(keys, &map).as_bytes());
        (pointer, map)
    }
}

fn decode_candidate(keys: FilesystemObjectKeyspace, inode: &InodeRecord,
    pointer: &[u8], map: &[u8],
) -> Result<(ObjectKey, Span)> {
    if inode.kind() != tidefs_types_vfs_core::NodeKind::File || inode.size != SPAN as u64
        || pointer.len() != POINTER_LEN || !pointer.starts_with(POINTER_MAGIC)
        || !map_len_allowed(map.len()) || !map.starts_with(SPAN_MAGIC)
    {
        return Err(invalid("unsupported mixed map envelope"));
    }
    let key = map_key(keys, map);
    if pointer[POINTER_MAGIC.len()..] != *key.as_bytes() {
        return Err(invalid("mixed span digest disagrees with pointer"));
    }
    let manifest = decode_content_manifest(&map[MAP_PREFIX..])?;
    if (manifest.inode_id, manifest.file_size, manifest.data_version, manifest.chunk_size)
        != (inode.inode_id, inode.size, inode.data_version, SPAN as u32)
        || manifest.chunks.len() < 2
        || manifest.chunks.iter().any(|row| row.data_version > inode.data_version)
    {
        return Err(invalid("mixed map does not match inode"));
    }
    let units = std::array::from_fn(|i| Unit {
        frame: map[SPAN_MAGIC.len() + 2 * i], source: map[SPAN_MAGIC.len() + 2 * i + 1],
    });
    let span = Span::new(manifest.chunks, units, 0)?;
    let mut newest = false;
    let mut dense = None;
    let mut short_used = [false; UNITS];
    for (pos, unit) in span.units.iter().enumerate() {
        let i = usize::from(unit.frame);
        let row = &span.frames[i];
        match row.len as usize {
            SPAN if row.data_version < inode.data_version && usize::from(unit.source) == pos
                && dense.is_none_or(|old| old == i) => { dense = Some(i); },
            UNIT if unit.source == 0 && !short_used[i] => {
                short_used[i] = true;
                newest |= row.data_version == inode.data_version;
            }
            _ => return Err(invalid("unsupported mixed span projection")),
        }
    }
    if !newest {
        return Err(invalid("mixed span lacks current data frame"));
    }
    Ok((key, span))
}

fn signed_rows(keys: FilesystemObjectKeyspace, inode: &InodeRecord, span: &Span,
    pointer: &[u8], key: ObjectKey, map: &[u8],
) -> Vec<TransactionManifestEntry> {
    use TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
    let mut rows = vec![
        TransactionManifestEntry { role: VersionedContent, object_key: keys.content(inode.inode_id, inode.data_version), checksum: checksum64(pointer) },
        TransactionManifestEntry { role: VersionedContentChunk, object_key: key, checksum: checksum64(map) },
    ];
    rows.extend(span.dependencies(keys, inode.inode_id).zip(&span.frames).map(|(key, row)|
        TransactionManifestEntry { role: VersionedContentChunk, object_key: key, checksum: row.checksum }));
    rows
}

pub(super) fn planned_rows(pool: &Pool, keys: FilesystemObjectKeyspace, inode: &InodeRecord,
    pointer: &[u8], map: &[u8], leaf: &[u8], new: tidefs_local_object_store::pool::RawDependencyBirth,
    reads: &mut ReplacementDependencyReader<'_>,
) -> Result<Option<(ObjectKey, Vec<TransactionManifestEntry>)>> {
    let (key, span) = decode_candidate(keys, inode, pointer, map)?;
    let (fresh, row) = span.frames.iter().enumerate().find(|(_, row)| row.data_version == inode.data_version)
        .ok_or_else(|| invalid("mixed span lacks staged frame"))?;
    let expected_key = keys.content_chunk(inode.inode_id, row.data_version, row.chunk_index);
    let expected_birth = SmallMapBirth { pool: pool.pool_guid(), member: new.member,
        topology: new.topology, payload_sequence: new.payload_sequence,
        receipt_sequence: new.receipt_sequence, digest: new.payload_digest };
    let body = decode_content_chunk_frame(leaf)?;
    if new.key != expected_key || new.payload_len != chunk_wire_len(UNIT as u64)
        || row.placement_receipt_generation != new.receipt_generation || row.checksum != new.payload_checksum
        || row.checksum != checksum64(leaf) || row.small_map_birth != Some(expected_birth)
        || (body.inode_id, body.data_version, body.chunk_index) != (inode.inode_id, inode.data_version, 0)
        || body.payload.len() != UNIT || body.algorithm != ContentCompressionAlgorithm::None
    {
        return Err(invalid("planned mixed leaf disagrees with map"));
    }
    // Validate every surviving exact frame once, excluding the not-yet-sealed frame.
    let mut retained = [false; UNITS];
    retained[..span.frames.len()].fill(true);
    retained[fresh] = false;
    if !span.checked_frames(pool, keys, inode.inode_id, &retained, reads, |_, _| {})? { return Ok(None); }
    Ok(Some((key, signed_rows(keys, inode, &span, pointer, key, map))))
}

fn load(pool: &Pool, keys: FilesystemObjectKeyspace, inode: &InodeRecord, pointer: &[u8], reads: &mut ReplacementDependencyReader<'_>,
) -> Result<Option<(ObjectKey, Span, Vec<u8>)>> {
    if !pointer.starts_with(POINTER_MAGIC) { return Ok(None); }
    if keys.dataset_id() != ROOT_DATASET_ID {
        return Err(invalid("mixed span trial requires root dataset"));
    }
    let key = ObjectKey::from_bytes32(pointer.get(POINTER_MAGIC.len()..)
        .and_then(|bytes| bytes.try_into().ok()).ok_or_else(|| invalid("invalid mixed pointer length"))?);
    let quote = pool.quote_raw_dependency_read(key, MAX_MAP_LEN as u64).filter(|q| map_len_allowed(q.payload_len() as usize))
        .ok_or_else(|| invalid("mixed span map pair unavailable"))?;
    let (map, _) = reads.read(&quote)?
        .ok_or_else(|| invalid("cannot verify mixed span map frame"))?;
    let (key, span) = decode_candidate(keys, inode, pointer, &map)?;
    Ok(Some((key, span, map)))
}

/// Read the signed dense layout and plan a birth from the current receipt.
/// The result has not authenticated the frame body. `planned_rows` must
/// check the exact retained payload before anything enters the prefix.
pub(super) fn plan_dense_source(pool: &Pool, keys: FilesystemObjectKeyspace, inode: &InodeRecord,
    signed: &[TransactionManifestEntry], credit: &mut ReplacementReadCredit,
) -> Result<Option<ContentChunkRef>> {
    use TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
    let [layout, frame] = signed else { return Err(invalid("dense source requires two signed rows")); };
    let layout_key = keys.content(inode.inode_id, inode.data_version);
    if layout.role != VersionedContent || layout.object_key != layout_key || frame.role != VersionedContentChunk {
        return Err(invalid("signed dense layout has wrong identity"));
    }
    let len = crate::encoding::manifest_wire_len(1).expect("fixed single-row layout");
    let quote = pool.quote_raw_dependency_read(layout_key, len).filter(|q| q.payload_len() == len)
        .ok_or_else(|| invalid("dense source has no bounded layout pair"))?;
    let mut reads = pool.replacement_dependency_reader(credit);
    let Some((bytes, _)) = reads.read(&quote)? else { return Ok(None); };
    if checksum64(&bytes) != layout.checksum { return Err(invalid("dense layout differs from signed row")); }
    let decoded = crate::decode_content_layout(&bytes)?;
    crate::validate_content_layout(inode.inode_id, inode, &decoded)?;
    let ContentLayout::Chunked(mapping) = decoded else { return Err(invalid("expected dense chunk layout")); };
    let [mut row]: [ContentChunkRef; 1] = mapping.chunks.try_into().map_err(|_| invalid("expected one dense frame"))?;
    let key = keys.content_chunk(inode.inode_id, row.data_version, row.chunk_index);
    if row.is_hole() || row.chunk_index != 0 || row.len as usize != SPAN || row.small_map_birth.is_some()
        || frame.object_key != key || frame.checksum != row.checksum
    {
        return Err(invalid("dense layout differs from signed frame row"));
    }
    let len = chunk_wire_len(SPAN as u64);
    let quote = pool.quote_raw_dependency_read(key, len).filter(|q| q.payload_len() == len)
        .ok_or_else(|| invalid("dense source has no bounded frame pair"))?;
    let Some(receipt) = reads.observe_receipt(&quote)? else { return Ok(None); };
    if receipt.generation != row.placement_receipt_generation { return Err(invalid("dense receipt generation changed")); }
    let (member, topology, payload_sequence, receipt_sequence) = pool.raw_receipt_identity(DeviceIoClass::Data, key)
        .ok_or_else(|| invalid("dense source lost raw frame identity"))?.stable_coordinates();
    row.small_map_birth = Some(SmallMapBirth { pool: pool.pool_guid(), member, topology,
        payload_sequence, receipt_sequence, digest: receipt.payload_digest });
    Ok(Some(row))
}

// A test writer may edit only the exact span already authorized by the
// signed predecessor rows. Writable import and ordinary reads stay closed.
pub(super) fn selected_for_trial(pool: &Pool, keys: FilesystemObjectKeyspace, inode: &InodeRecord,
    signed: &[TransactionManifestEntry], credit: &mut ReplacementReadCredit,
) -> Result<Span> {
    let pointer_key = keys.content(inode.inode_id, inode.data_version);
    let quote = pool.quote_raw_dependency_read(pointer_key, POINTER_LEN as u64)
        .filter(|q| q.payload_len() == POINTER_LEN as u64)
        .ok_or_else(|| invalid("missing selected mixed pointer"))?;
    let mut reads = pool.replacement_dependency_reader(credit);
    let (pointer, _) = reads.read(&quote)?.ok_or_else(|| invalid("cannot verify selected mixed pointer"))?;
    let (key, span, map) = load(pool, keys, inode, &pointer, &mut reads)?
        .ok_or_else(|| invalid("expected selected mixed pointer"))?;
    if signed_rows(keys, inode, &span, &pointer, key, &map) != signed {
        return Err(invalid("mixed span disagrees with signed predecessor rows"));
    }
    Ok(span)
}

pub(super) fn recovery_rows(pool: &Pool, keys: FilesystemObjectKeyspace, inode: &InodeRecord,
    pointer: &[u8],
) -> Result<Option<Vec<TransactionManifestEntry>>> {
    if !pool.is_read_only() && pointer.starts_with(POINTER_MAGIC) {
        return Err(invalid("mixed span trial requires read-only root dataset"));
    }
    let Some((key, span, map)) = load(pool, keys, inode, pointer, &mut pool.replacement_dependency_reader(&mut credit()))? else { return Ok(None); };
    span.read_units(pool, keys, inode.inode_id, 0..UNITS, &mut credit())?;
    Ok(Some(signed_rows(keys, inode, &span, pointer, key, &map)))
}

pub(super) fn read_selected(pool: &Pool, keys: FilesystemObjectKeyspace, inode: &InodeRecord,
    pointer: &[u8], offset: usize, len: usize,
) -> Result<Option<Vec<u8>>> {
    if !pool.is_read_only() && pointer.starts_with(POINTER_MAGIC) {
        return Err(invalid("mixed span trial requires read-only root dataset"));
    }
    let Some((_, span, _)) = load(pool, keys, inode, pointer, &mut pool.replacement_dependency_reader(&mut credit()))? else { return Ok(None); };
    let end = offset.checked_add(len).filter(|end| *end <= SPAN)
        .ok_or_else(|| invalid("mixed read beyond EOF"))?;
    if len == 0 { return Ok(Some(Vec::new())); }
    let first = offset / UNIT;
    let units = span.read_units(pool, keys, inode.inode_id, first..end.div_ceil(UNIT), &mut credit())?;
    let start = offset - first * UNIT;
    Ok(Some(units[start..start + len].to_vec()))
}

fn credit() -> ReplacementReadCredit { ReplacementReadCredit { reads: 256, bytes: 512 << 10 } }

#[test]
fn mixed_span_resolves_exact_raw_frame_slices() {
    let tmp = tempfile::tempdir().unwrap();
    let member = tmp.path().join("member.img");
    File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let devices = [member.clone()];
    let open = |policy| {
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(tmp.path(), &devices,
            "tidefs", Default::default(), StoreOptions::default(), RootAuthenticationKey::demo_key(), policy).unwrap();
        fs.stop_background_scheduler();
        fs
    };
    let mut fs = open(RecoveryPolicy::default());
    let mut original = vec![0; SPAN * 2];
    for (i, page) in original.chunks_exact_mut(UNIT).enumerate() { page.fill(i as u8 + 1); }
    fs.create_file("/data", 0o640).unwrap();
    fs.write_file("/data", 0, &original).unwrap();
    fs.sync_all().unwrap();
    fs.create_snapshot("before").unwrap();
    fs.sync_all().unwrap();

    let selected = *fs.store.dataset_root(ROOT_DATASET_ID).unwrap();
    let keys = fs.object_keyspace();
    let mut record = fs.stat("/data").unwrap();
    let inode = record.inode_id;
    let reader = fs.mounted_content_reader();
    let ContentLayout::Chunked(mapping) = reader.read_layout(inode, &record).unwrap() else { panic!("expected dense chunks"); };
    assert_eq!(mapping.chunk_size as usize, SPAN);
    let mut a = mapping.chunks[1].clone();
    a.small_map_birth = Some(reader.small_map_birth(inode, &a, true).unwrap());
    let a_key = keys.content_chunk(inode, a.data_version, a.chunk_index);

    // This writes a real receipted short frame without changing the selected file.
    record.data_version += 1;
    let replacement = vec![0xd6; UNIT];
    let wire = encode_content_chunk(&record, a.chunk_index, &replacement, &ContentCompressionPolicy::off()).unwrap();
    let b_key = keys.content_chunk(inode, record.data_version, a.chunk_index);
    let pool = fs.store.pool_mut();
    let (_, receipt) = pool.put_with_receipt(DeviceIoClass::Data, b_key, &wire).unwrap();
    pool.sync_all().unwrap();
    let (device, topology, payload_sequence, receipt_sequence) = pool.raw_receipt_identity(DeviceIoClass::Data, b_key).unwrap().stable_coordinates();
    let b = ContentChunkRef { chunk_index: a.chunk_index, data_version: record.data_version,
        len: UNIT as u32, checksum: checksum64(&wire), placement_receipt_generation: receipt.generation,
        small_map_birth: Some(SmallMapBirth { pool: pool.pool_guid(), member: device, topology,
            payload_sequence, receipt_sequence, digest: receipt.payload_digest }) };
    let mut units = std::array::from_fn(|i| Unit { frame: 0, source: i as u8 });
    units[1] = Unit { frame: 1, source: 0 };
    let span = Span::new(vec![a.clone(), b.clone()], units, a.chunk_index).unwrap();
    assert_eq!(span.dependencies(keys, inode).collect::<Vec<_>>(), [a_key, b_key]);
    let mut expected = original[SPAN..].to_vec();
    expected[UNIT..2 * UNIT].copy_from_slice(&replacement);
    let qa = pool.quote_raw_dependency_read(a_key, chunk_wire_len(SPAN as u64)).unwrap().credit();
    let qb = pool.quote_raw_dependency_read(b_key, chunk_wire_len(UNIT as u64)).unwrap().credit();
    let exact = ReplacementReadCredit { reads: qa.reads + qb.reads, bytes: qa.bytes + qb.bytes };
    let mut budget = exact;
    assert_eq!(span.read_units(pool, keys, inode, 0..UNITS, &mut budget).unwrap(), expected);
    assert_eq!((budget.reads, budget.bytes), (0, 0));
    let mut too_short = ReplacementReadCredit { bytes: exact.bytes - 1, ..exact };
    assert!(span.read_units(pool, keys, inode, 0..UNITS, &mut too_short).is_err());
    assert_eq!(too_short.bytes, exact.bytes - 1);
    let mut budget = qb;
    assert_eq!(span.read_units(pool, keys, inode, 1..2, &mut budget).unwrap(), replacement);
    assert_eq!((budget.reads, budget.bytes), (0, 0));
    let mut budget = qa;
    assert_eq!(span.read_units(pool, keys, inode, 2..3, &mut budget).unwrap(), original[SPAN + 2 * UNIT..SPAN + 3 * UNIT]);
    assert_eq!((budget.reads, budget.bytes), (0, 0));
    eprintln!("quoted reads/bytes: whole span {}/{}, replacement-only {}/{}, retained-only {}/{}",
        exact.reads, exact.bytes, qb.reads, qb.bytes, qa.reads, qa.bytes);

    let mut invalid_units = units;
    invalid_units[0] = Unit { frame: 1, source: 0 };
    assert!(Span::new(vec![a.clone(), b.clone()], invalid_units, a.chunk_index).is_err());
    invalid_units = units;
    invalid_units[1].source = 1;
    assert!(Span::new(vec![a.clone(), b.clone()], invalid_units, a.chunk_index).is_err());
    let mut conflict = a.clone();
    conflict.small_map_birth.as_mut().unwrap().payload_sequence += 1;
    assert!(Span::new(vec![a.clone(), conflict.clone()], units, a.chunk_index).is_err());
    let changed = Span::new(vec![conflict, b.clone()], units, a.chunk_index).unwrap();
    let mut unchanged_credit = exact;
    assert!(changed.read_units(pool, keys, inode, 0..UNITS, &mut unchanged_credit).is_err());
    assert_eq!(unchanged_credit.bytes, exact.bytes);

    let file = OpenOptions::new().read(true).write(true).open(member).unwrap();
    let location = pool.raw_primary_store().location_of(a_key).unwrap();
    // Damage an untouched byte in the retained right slice. A patch-only
    // read may still succeed; a whole-span or either A slice must fail.
    let at = location.payload_offset + chunk_wire_len(0) + (2 * UNIT) as u64;
    let mut saved = [0];
    file.read_exact_at(&mut saved, at).unwrap();
    file.write_all_at(&[saved[0] ^ 1], at).unwrap();
    file.sync_data().unwrap();
    assert!(span.read_units(pool, keys, inode, 0..UNITS, &mut credit()).is_err());
    assert!(span.read_units(pool, keys, inode, 0..1, &mut credit()).is_err());
    assert_eq!(span.read_units(pool, keys, inode, 1..2, &mut credit()).unwrap(), replacement);
    file.write_all_at(&saved, at).unwrap();
    file.sync_data().unwrap();
    assert_eq!(span.read_units(pool, keys, inode, 0..UNITS, &mut credit()).unwrap(), expected);
    drop(file);
    assert_eq!(fs.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
    assert_eq!(fs.read_file("/data").unwrap(), original);
    drop(fs);

    let mut reopened = open(RecoveryPolicy::ReadOnly);
    assert_eq!(reopened.store.dataset_root(ROOT_DATASET_ID), Some(&selected));
    assert_eq!(reopened.read_file("/data").unwrap(), original);
    assert_eq!(reopened.extract_snapshot_file_from_open_pool("before", "/data").unwrap(), original);
}
