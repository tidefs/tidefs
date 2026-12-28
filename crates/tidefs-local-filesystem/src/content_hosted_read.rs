// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use crate::encoding::Decoder;
use std::ops::Range;
use tidefs_local_object_store::host_io::Image;
use tidefs_local_object_store::pool::HostedMemberRecord;

pub(in crate) struct Chunk {
    row: ContentChunkRef,
    pub key: ObjectKey,
    pub expected: (u64, u64),
    pub output: Range<usize>,
    input: Range<usize>,
}

pub(in crate) enum InspectedChunk {
    Plain(Range<usize>),
    Lz4(Range<usize>),
}

impl Chunk {
    pub fn checksum(&self) -> IntegrityDigest64 { self.row.checksum }
    pub fn len(&self) -> usize { self.row.len as usize }

    /// Validate the referenced frame before a cache fill or a transform.
    /// A plain interval can borrow its member image. A compressed interval
    /// needs a separate, prepaid output of exactly the referenced length.
    pub fn inspect(&self, inode: InodeId, record: &HostedMemberRecord) -> Result<InspectedChunk> {
        let invalid = || FileSystemError::CorruptState {
            reason: "host READ frame disagrees with the verified content manifest",
        };
        let raw = record.bytes();
        if record.checksum() != self.row.checksum || self.input.end > self.len() { return Err(invalid()); }
        if raw.len() as u64 == self.expected.1 {
            let payload = decode_plain_member_chunk(inode, &self.row, raw, record.checksum())
                .ok_or_else(invalid)?;
            let base = raw.len() - payload.len();
            return Ok(InspectedChunk::Plain(base + self.input.start..base + self.input.end));
        }
        let frame = decode_content_chunk_frame(raw).map_err(|_| invalid())?;
        if frame.inode_id != inode || frame.data_version != self.row.data_version
            || frame.chunk_index != self.row.chunk_index || frame.payload.is_empty()
            || frame.payload.len() >= self.len() || frame.algorithm == ContentCompressionAlgorithm::None
        { return Err(invalid()); }
        if !cfg!(feature = "data-policy") || frame.algorithm != ContentCompressionAlgorithm::Lz4 {
            return Err(FileSystemError::Unsupported {
                operation: "hosted content decode", reason: "codec workspace is not bounded on the hosted path",
            });
        }
        if frame.payload.get(..4) != Some(self.row.len.to_le_bytes().as_slice()) { return Err(invalid()); }
        let begin = (frame.payload.as_ptr() as usize).checked_sub(raw.as_ptr() as usize).ok_or_else(invalid)?;
        let end = begin.checked_add(frame.payload.len()).filter(|&end| end <= raw.len()).ok_or_else(invalid)?;
        Ok(InspectedChunk::Lz4(begin..end))
    }

    /// Reuse the same authenticated frame inspection on both sides of
    /// read-modify-write. This Vec is the mutable patch destination, not
    /// a cached decoded copy. Leave room for an extended short tail.
    pub(super) fn patch_seed(
        manifest: &ContentManifestObject, keyspace: FilesystemObjectKeyspace, row: &ContentChunkRef,
        record: &HostedMemberRecord, new_size: u64, budget: &WorkerBudget,
    ) -> Result<Option<Vec<u8>>> {
        let invalid = || FileSystemError::CorruptState { reason: "invalid predecessor for hosted patch" };
        let start = content_chunk_start(manifest.chunk_size, row.chunk_index)?;
        let chunk = project_chunk(manifest, keyspace, row, start, row.len as usize).ok_or_else(invalid)?;
        let next = content_chunk_len(manifest.chunk_size, new_size, row.chunk_index)? as usize;
        let len = chunk.len();
        let storage = || Vec::with_capacity(len.max(next));
        match chunk.inspect(manifest.inode_id, record) {
            Ok(InspectedChunk::Plain(range)) => {
                let mut bytes = storage();
                bytes.extend_from_slice(&record.bytes()[range]);
                Ok(Some(bytes))
            }
            Ok(InspectedChunk::Lz4(payload)) => {
                tidefs_local_object_store::primitives::decode(budget, len, || {
                    let mut bytes = storage();
                    bytes.resize(len, 0);
                    decode_lz4_chunk_into(&record.bytes()[payload], &mut bytes).map_err(|_| invalid())?;
                    Ok(Some(bytes))
                })
            }
            Err(FileSystemError::Unsupported { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The caller owns the verified input and funded destination. Do not
    /// acquire another worker from inside the accepted transform.
    pub fn decode(len: usize, payload: &[u8]) -> std::io::Result<Image> {
        Image::initialize(len, |output| decode_lz4_chunk_into(payload, output))
    }

    pub fn decoded_range(&self) -> Range<usize> {
        self.input.clone()
    }
}

/// Only a full plain first chunk at the inode's current version can use
/// the combined acquisition. The verified manifest can still disagree.
pub(in crate) fn leaf_hint(keyspace: FilesystemObjectKeyspace, file: FileContentIdentity)
    -> Option<(u64, ObjectKey, u64)>
{
    if cfg!(feature = "data-policy") || file.size == 0 || file.size > u64::from(content_chunk_size()) {
        return None;
    }
    let key = keyspace.scope(content_chunk_object_key_for_version(file.inode, file.data_version, 0));
    Some((crate::encoding::manifest_wire_len(1)?, key, crate::encoding::chunk_wire_len(file.size)))
}

/// Verify the entire parent before interpreting the second range. A
/// sparse or inherited row remains on the ordinary manifest path.
pub(in crate) fn whole_leaf(file: FileContentIdentity, keyspace: FilesystemObjectKeyspace,
    key: ObjectKey, manifest: &[u8],
) -> Result<Option<Chunk>> {
    let size = usize::try_from(file.size).map_err(|_| FileSystemError::SizeOverflow { requested: file.size })?;
    let mut row = None;
    let supported = composite_chunks(file, manifest, keyspace, 0, size, |chunk, count| {
        if count != 1 || chunk.key != key || chunk.output != (0..size) || chunk.len() != size {
            return false;
        }
        row = Some(chunk);
        true
    })?;
    Ok(row.filter(|_| supported))
}

pub(in crate) fn content_key(keyspace: FilesystemObjectKeyspace, file: FileContentIdentity) -> ObjectKey {
    keyspace.scope(content_object_key_for_version(file.inode, file.data_version))
}

pub(in crate) fn decode(file: FileContentIdentity, bytes: &[u8]) -> Result<ContentLayout> {
    let layout = decode_content_layout(bytes)?;
    validate_layout_identity(file, &layout)?;
    Ok(layout)
}

pub(in crate) fn is_manifest(bytes: &[u8]) -> bool {
    bytes.starts_with(&CONTENT_MANIFEST_MAGIC) || bytes.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC)
}

/// Verify the same inline fields and optional checksum as the owned codec
/// without copying the data out of its original sealed member image.
pub(in crate) fn inline_payload(file: FileContentIdentity, bytes: &[u8]) -> Result<Range<usize>> {
    let invalid = || FileSystemError::CorruptState { reason: "host READ inline object disagrees with the verified inode" };
    let (body, stored_checksum) = split_inline_checksum(bytes)?;
    let mut decoder = Decoder::new("local filesystem content", body);
    decoder.expect_magic(CONTENT_MAGIC)?;
    if decoder.read_u16()? != FILESYSTEM_FORMAT_VERSION { return Err(invalid()); }
    let encoding = decoder.read_u16()?;
    if encoding > CONTENT_INLINE_CHECKSUM_ENCODING_VERSION || (encoding == 0) != stored_checksum.is_none()
        || InodeId::new(decoder.read_u64()?) != file.inode || decoder.read_u64()? != file.data_version
    { return Err(invalid()); }
    let count = decoder.read_count()?;
    if count as u64 != file.size { return Err(invalid()); }
    let payload_at = body.len().checked_sub(count).ok_or_else(invalid)?;
    decoder.read_bytes(count)?;
    decoder.finish()?;
    if stored_checksum.is_some_and(|expected| checksum64(body) != expected) { return Err(invalid()); }
    Ok(payload_at..body.len())
}

/// A checked interval is relative to the original sealed member image.
/// The request may never include the framing or adjacent stored checksum.
pub(in crate) fn inline_projection(payload: &Range<usize>, offset: u64, len: usize) -> Option<Range<usize>> {
    let start = payload.start.checked_add(usize::try_from(offset).ok()?)?;
    let end = start.checked_add(len)?;
    (len != 0 && end <= payload.end).then_some(start..end)
}

/// Verify the entire manifest, retaining only projected materialized
/// intervals. A refusal to retain rows cannot skip any integrity check.
pub(in crate) fn composite_chunks(
    file: FileContentIdentity, bytes: &[u8], keyspace: FilesystemObjectKeyspace, offset: u64, len: usize,
    mut project: impl FnMut(Chunk, usize) -> bool,
) -> Result<bool> {
    let (mut decoder, manifest, count) = decode_manifest_header(bytes)?;
    let expected = validate_manifest_header(file, &manifest, count)?;
    let mut previous = None;
    let mut supported = true;
    let limit = count.min(1 + len.div_ceil(manifest.chunk_size as usize));
    for _ in 0..count {
        let row = decode_manifest_row(&mut decoder)?;
        validate_manifest_row(&manifest, expected, previous, &row)?;
        previous = Some(row.chunk_index);
        if supported {
            if let Some(chunk) = project_chunk(&manifest, keyspace, &row, offset, len) {
                supported = project(chunk, limit);
            }
        }
    }
    decoder.finish()?;
    Ok(supported)
}

pub(in crate) fn chunks(
    manifest: &ContentManifestObject, keyspace: FilesystemObjectKeyspace, offset: u64, len: usize,
    mut project: impl FnMut(Chunk, usize) -> bool,
) -> bool {
    if len == 0 { return true; }
    let Some(end) = offset.checked_add(len as u64) else { return false; };
    let grain = u64::from(manifest.chunk_size);
    let first = manifest.chunks.partition_point(|row| row.chunk_index < offset / grain);
    let limit = manifest.chunks.len().min(1 + len.div_ceil(manifest.chunk_size as usize));
    for row in manifest.chunks[first..].iter().take_while(|row| row.chunk_index <= (end - 1) / grain) {
        if let Some(chunk) = project_chunk(manifest, keyspace, row, offset, len) {
            if !project(chunk, limit) { return false; }
        }
    }
    true
}

fn project_chunk(
    manifest: &ContentManifestObject, keyspace: FilesystemObjectKeyspace,
    row: &ContentChunkRef, offset: u64, len: usize,
) -> Option<Chunk> {
    if row.is_hole() { return None; }
    let start = row.chunk_index.checked_mul(u64::from(manifest.chunk_size))?;
    let end = offset.checked_add(len as u64)?;
    let from = usize::try_from(offset.saturating_sub(start)).ok()?;
    let to = end.checked_sub(start)?.min(u64::from(row.len)) as usize;
    if from >= to { return None; }
    let dst = usize::try_from(start.saturating_sub(offset)).ok()?;
    Some(Chunk {
        row: row.clone(),
        key: keyspace.scope(content_chunk_object_key_for_version(manifest.inode_id, row.data_version, row.chunk_index)),
        expected: (row.placement_receipt_generation, plain_content_frame_len(row)),
        output: dst..dst + to - from,
        input: from..to,
    })
}
