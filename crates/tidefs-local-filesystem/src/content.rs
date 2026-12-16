// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::{BTreeMap, HashMap};
use std::convert::TryFrom;
use std::thread::{self, JoinHandle};
use std::vec;

use rayon::prelude::*;

use tidefs_cache_core::{governor::BufferedManifestCharge, Governor};
use tidefs_dataset_lifecycle::DatasetId;
#[cfg(feature = "data-policy")]
use tidefs_dedup::{decide_inline_dedup, InlineDedupDecision};
use tidefs_local_object_store::pool::{
    PlacementReceipt, PoolStoreMut, PreparedMemberMetadata, PreparedMemberReads, PrepublicationLeaf, PrepublicationParent, PreparedMirrorMetadata, RawProtectionIdentity, RawReceiptIdentity,
    DETACHED_MEMBER_METADATA_LIMIT,
};
use tidefs_local_object_store::worker_budget::{WorkerBudget, WorkerPermit};
use tidefs_local_object_store::DeviceIoClass;
use tidefs_local_object_store::Pool;
use tidefs_local_object_store::{
    checksum64, IntegrityDigest64, LocalObjectStore, ObjectKey, StoredObject,
};
use tidefs_types_vfs_core::InodeId;

use crate::ack_receipt::{classify_read_receipt, ReadReceiptEvidence};
use crate::constants::*;
use crate::dedup::DedupIndex;
use crate::encoding::{
    decode_content, decode_content_chunk, decode_content_chunk_frame, decode_content_manifest,
    decode_dedup_redirect,
    decode_manifest_header, decode_manifest_row, encode_content, encode_content_chunk,
    encode_content_manifest, encode_content_manifest_sparse, is_dedup_redirect, split_inline_checksum,
};
use crate::error::FileSystemError;
use crate::object_keys::{
    content_chunk_object_key_for_version, content_dedup_object_key, content_object_key_for_version,
    FilesystemObjectKeyspace,
};
use crate::types::*;
use crate::{ContentChunkObject, ContentChunkRef, ContentLayout, ContentManifestObject, Result};

/// Trait abstracting content-store I/O so that mutation functions can accept
/// either a receipt-producing [`PoolStoreMut`] (VFS write path) or a raw
/// [`LocalObjectStore`] (transaction serialisation path). Pool-backed reads
/// require current placement authority; only explicit raw-store callers retain
/// receiptless and same-key historical behavior.
pub(crate) trait ContentWriteStore {
    fn keyspace(&self) -> FilesystemObjectKeyspace {
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID)
    }

    fn physical_key(&self, key: ObjectKey) -> ObjectKey {
        key
    }

    fn get(&self, key: ObjectKey) -> Result<Option<Vec<u8>>>;

    fn get_with_receipt_generation(
        &self,
        key: ObjectKey,
    ) -> Result<Option<(Vec<u8>, Option<u64>)>> {
        Ok(self.get(key)?.map(|bytes| (bytes, None)))
    }

    fn put_with_receipt(&mut self, key: ObjectKey, payload: &[u8]) -> Result<PlacementReceipt>;

    /// Publish immutable prepublication objects and return receipts in input order.
    ///
    /// Raw compatibility stores retain the ordinary per-object implementation.
    /// Pool-backed stores override this with one durability barrier for the
    /// complete batch before any receipt is returned to a manifest builder.
    fn put_prepublication_batch_with_receipts(
        &mut self,
        entries: &[(ObjectKey, &[u8])],
    ) -> Result<Vec<PlacementReceipt>> {
        entries
            .iter()
            .map(|(key, payload)| self.put_with_receipt(*key, payload))
            .collect()
    }

    /// Seal dependent and leaf content without exposing unverified receipts.
    fn put_prepublication_data_with_parent(
        &mut self,
        entries: &[(ObjectKey, &[u8])],
        parent: ObjectKey,
        mut encode_parent: impl FnMut(&[PrepublicationLeaf]) -> Vec<u8>,
    ) -> Result<PlacementReceipt> {
        let receipts = self.put_prepublication_batch_with_receipts(entries)?;
        if receipts.len() != entries.len()
            || receipts
                .iter()
                .zip(entries)
                .any(|(receipt, (key, _))| receipt.object_key != self.physical_key(*key))
        {
            return Err(FileSystemError::CorruptState {
                reason: "prepublication content batch returned unexpected receipts",
            });
        }
        let leaves: Vec<_> = receipts.iter().zip(entries).map(|(receipt, (_, bytes))| {
            PrepublicationLeaf { generation: receipt.generation, checksum: checksum64(bytes) }
        }).collect();
        let mut parents =
            self.put_prepublication_batch_with_receipts(&[(parent, &encode_parent(&leaves))])?;
        if parents.len() != 1 || parents[0].object_key != self.physical_key(parent) {
            return Err(FileSystemError::CorruptState {
                reason: "prepublication manifest batch returned an unexpected receipt",
            });
        }
        Ok(parents.remove(0))
    }

    fn put(&mut self, key: ObjectKey, payload: &[u8]) -> Result<StoredObject>;

    /// Observe a physical identity after an immutable batch has been sealed.
    /// A birth alone is not evidence that the submitted payload was valid.
    fn current_raw_birth(&self, _key: ObjectKey) -> Option<RawReceiptIdentity> {
        None
    }

    fn raw_store(&self) -> &LocalObjectStore;
    fn raw_store_mut(&mut self) -> &mut LocalObjectStore;
}

/// Exact layout emitted by one completed content rewrite.
///
/// A Pool-backed writer may carry this layout directly into allocation and
/// reclaim planning when every non-hole object plus the manifest received a
/// nonzero placement receipt. Raw compatibility stores retain their existing
/// zero-generation behavior and therefore do not produce that authority.
pub(crate) struct ContentWriteOutcome {
    layout: ContentLayout,
    has_persisted_receipt_authority: bool,
    checked_batch_chunks: Vec<(ObjectKey, ContentChunkRef, RawReceiptIdentity)>,
}

impl ContentWriteOutcome {
    fn chunked(manifest: ContentManifestObject, manifest_receipt: PlacementReceipt) -> Self {
        Self::chunked_with_generation(manifest, manifest_receipt.generation)
    }

    pub(super) fn chunked_with_generation(manifest: ContentManifestObject, generation: u64) -> Self {
        let has_persisted_receipt_authority = generation > 0
            && manifest
                .chunks
                .iter()
                .all(|chunk| chunk.is_hole() || chunk.placement_receipt_generation > 0);
        Self {
            layout: ContentLayout::Chunked(manifest),
            has_persisted_receipt_authority,
            checked_batch_chunks: Vec::new(),
        }
    }

    pub(super) fn planned_layout(manifest: ContentManifestObject) -> Self {
        Self::chunked_with_generation(manifest, 0)
    }

    pub(super) fn layout(&self) -> &ContentLayout { &self.layout }

    pub(crate) fn receipted_layout(&self) -> Option<&ContentLayout> {
        self.has_persisted_receipt_authority.then_some(&self.layout)
    }
}

/// Dataset-scoped view of content I/O.
///
/// Content encodings retain logical per-filesystem keys (including dedup
/// redirect targets), while every object-store operation is translated into
/// the mounted dataset's physical key domain at this one boundary.
pub(crate) struct FilesystemContentWriteStore<S> {
    inner: S,
    keyspace: FilesystemObjectKeyspace,
}

impl<S> FilesystemContentWriteStore<S> {
    pub(crate) fn new(inner: S, dataset_id: DatasetId) -> Self {
        Self {
            inner,
            keyspace: FilesystemObjectKeyspace::new(dataset_id),
        }
    }
}

impl<S: ContentWriteStore> ContentWriteStore for FilesystemContentWriteStore<S> {
    fn keyspace(&self) -> FilesystemObjectKeyspace {
        self.keyspace
    }

    fn physical_key(&self, key: ObjectKey) -> ObjectKey {
        self.keyspace.scope(key)
    }

    fn get(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        self.inner.get(self.physical_key(key))
    }

    fn get_with_receipt_generation(
        &self,
        key: ObjectKey,
    ) -> Result<Option<(Vec<u8>, Option<u64>)>> {
        self.inner
            .get_with_receipt_generation(self.physical_key(key))
    }

    fn put_with_receipt(&mut self, key: ObjectKey, payload: &[u8]) -> Result<PlacementReceipt> {
        self.inner
            .put_with_receipt(self.keyspace.scope(key), payload)
    }

    fn put_prepublication_batch_with_receipts(
        &mut self,
        entries: &[(ObjectKey, &[u8])],
    ) -> Result<Vec<PlacementReceipt>> {
        let scoped = entries
            .iter()
            .map(|(key, payload)| (self.keyspace.scope(*key), *payload))
            .collect::<Vec<_>>();
        self.inner.put_prepublication_batch_with_receipts(&scoped)
    }

    fn put_prepublication_data_with_parent(
        &mut self,
        entries: &[(ObjectKey, &[u8])],
        parent: ObjectKey,
        encode_parent: impl FnMut(&[PrepublicationLeaf]) -> Vec<u8>,
    ) -> Result<PlacementReceipt> {
        let scoped: Vec<_> = entries
            .iter()
            .map(|(key, payload)| (self.keyspace.scope(*key), *payload))
            .collect();
        self.inner.put_prepublication_data_with_parent(
            &scoped,
            self.keyspace.scope(parent),
            encode_parent,
        )
    }

    fn put(&mut self, key: ObjectKey, payload: &[u8]) -> Result<StoredObject> {
        self.inner.put(self.keyspace.scope(key), payload)
    }

    fn current_raw_birth(&self, key: ObjectKey) -> Option<RawReceiptIdentity> {
        self.inner.current_raw_birth(self.keyspace.scope(key))
    }

    fn raw_store(&self) -> &LocalObjectStore {
        self.inner.raw_store()
    }

    fn raw_store_mut(&mut self) -> &mut LocalObjectStore {
        self.inner.raw_store_mut()
    }
}

impl<'a> ContentWriteStore for PoolStoreMut<'a> {
    fn get(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        Ok(PoolStoreMut::get_with_current_receipt(self, key)?.map(|(bytes, _receipt)| bytes))
    }

    fn get_with_receipt_generation(
        &self,
        key: ObjectKey,
    ) -> Result<Option<(Vec<u8>, Option<u64>)>> {
        Ok(PoolStoreMut::get_with_current_receipt(self, key)?
            .map(|(bytes, receipt)| (bytes, Some(receipt.generation))))
    }

    fn put_with_receipt(&mut self, key: ObjectKey, payload: &[u8]) -> Result<PlacementReceipt> {
        Ok(PoolStoreMut::put_with_receipt(self, key, payload)?.1)
    }
    fn put_prepublication_batch_with_receipts(
        &mut self,
        entries: &[(ObjectKey, &[u8])],
    ) -> Result<Vec<PlacementReceipt>> {
        Ok(PoolStoreMut::put_prepublication_data_batch(self, entries)?)
    }
    fn put_prepublication_data_with_parent(
        &mut self,
        entries: &[(ObjectKey, &[u8])],
        parent: ObjectKey,
        encode_parent: impl FnMut(&[PrepublicationLeaf]) -> Vec<u8>,
    ) -> Result<PlacementReceipt> {
        Ok(PoolStoreMut::put_prepublication_data_with_parent(
            self,
            entries,
            parent,
            encode_parent,
        )?)
    }

    fn put(&mut self, key: ObjectKey, payload: &[u8]) -> Result<StoredObject> {
        Ok(PoolStoreMut::put(self, key, payload)?)
    }
    fn current_raw_birth(&self, key: ObjectKey) -> Option<RawReceiptIdentity> {
        self.raw_placement_birth(key)
    }

    fn raw_store(&self) -> &LocalObjectStore {
        PoolStoreMut::raw_store(self)
    }
    fn raw_store_mut(&mut self) -> &mut LocalObjectStore {
        PoolStoreMut::raw_store_mut(self)
    }
}

impl<'a> ContentWriteStore for &'a mut LocalObjectStore {
    fn get(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        Ok(LocalObjectStore::get(self, key)?)
    }

    fn put_with_receipt(&mut self, key: ObjectKey, payload: &[u8]) -> Result<PlacementReceipt> {
        let _stored = LocalObjectStore::put(self, key, payload)?;
        let receipt = PlacementReceipt {
            object_key: key,
            epoch: 0,
            generation: 0,
            policy: Default::default(),
            failure_domain_level: tidefs_durability_layout::FailureDomainLevel::Device,
            payload_len: payload.len() as u64,
            shard_len: 0,
            payload_digest: [0u8; 32],
            targets: Vec::new(),
            planner_replay_receipt: None,
        };
        Ok(receipt)
    }
    fn put(&mut self, key: ObjectKey, payload: &[u8]) -> Result<StoredObject> {
        Ok(LocalObjectStore::put(self, key, payload)?)
    }
    fn raw_store(&self) -> &LocalObjectStore {
        self
    }
    fn raw_store_mut(&mut self) -> &mut LocalObjectStore {
        self
    }
}

impl ContentWriteStore for LocalObjectStore {
    fn get(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        Ok(LocalObjectStore::get(self, key)?)
    }

    fn put_with_receipt(&mut self, key: ObjectKey, payload: &[u8]) -> Result<PlacementReceipt> {
        let _stored = LocalObjectStore::put(self, key, payload)?;
        let receipt = PlacementReceipt {
            object_key: key,
            epoch: 0,
            generation: 0,
            policy: Default::default(),
            failure_domain_level: tidefs_durability_layout::FailureDomainLevel::Device,
            payload_len: payload.len() as u64,
            shard_len: 0,
            payload_digest: [0u8; 32],
            targets: Vec::new(),
            planner_replay_receipt: None,
        };
        Ok(receipt)
    }
    fn put(&mut self, key: ObjectKey, payload: &[u8]) -> Result<StoredObject> {
        Ok(LocalObjectStore::put(self, key, payload)?)
    }
    fn raw_store(&self) -> &LocalObjectStore {
        self
    }
    fn raw_store_mut(&mut self) -> &mut LocalObjectStore {
        self
    }
}

pub(crate) struct WriteChunkedContentOverlay<'a, S: ContentWriteStore> {
    pub dedup_enabled: bool,
    pub store: &'a mut S,
    pub inode_id: InodeId,
    pub old_record: &'a InodeRecord,
    pub new_record: &'a InodeRecord,
    pub overlay_offset: u64,
    pub overlay_bytes: &'a [u8],
    pub allow_holes: bool,
    pub confirmed_resize_layout: Option<&'a ContentLayout>,
    pub resize_tail: Option<(&'a ContentChunkRef, &'a [u8])>,
    pub dedup_index: &'a mut DedupIndex,
    #[cfg(feature = "quorum-write")]
    pub quorum_store: Option<&'a mut tidefs_quorum_write_runtime::QuorumObjectStore>,
    pub compression_policy: &'a ContentCompressionPolicy,
}

#[derive(Clone, Copy)]
pub(crate) struct ContentOverlayPatch<'a> {
    pub offset: u64,
    pub bytes: &'a [u8],
}

pub(crate) struct WriteChunkedContentPatchBatch<'a, S: ContentWriteStore> {
    pub dedup_enabled: bool,
    pub store: &'a mut S,
    pub inode_id: InodeId,
    pub old_record: &'a InodeRecord,
    pub new_record: &'a InodeRecord,
    pub patches: &'a [ContentOverlayPatch<'a>],
    pub allow_holes: bool,
    pub dedup_index: &'a mut DedupIndex,
    #[cfg(feature = "quorum-write")]
    pub quorum_store: Option<&'a mut tidefs_quorum_write_runtime::QuorumObjectStore>,
    pub compression_policy: &'a ContentCompressionPolicy,
    pub workers: Option<&'a mut WriteChunkWorkers>,
}

pub(crate) struct PunchHoleContent<'a, S: ContentWriteStore> {
    pub store: &'a mut S,
    pub inode_id: InodeId,
    pub old_record: &'a InodeRecord,
    pub verified_layout: Option<&'a ContentLayout>,
    pub verified_edges: BorrowedBoundaryRows<'a>,
    pub new_record: &'a InodeRecord,
    pub hole_offset: u64,
    pub hole_length: u64,
    #[cfg(feature = "quorum-write")]
    pub quorum_store: Option<&'a mut tidefs_quorum_write_runtime::QuorumObjectStore>,
    pub compression_policy: &'a ContentCompressionPolicy,
}

#[allow(dead_code)] // INTENT: issue #650 API consumed by later scrub routing.
#[derive(Clone, Copy, Debug)]
pub(crate) enum MountedContentScrubReadTarget<'a> {
    Inline,
    ContentChunk(&'a ContentChunkRef),
}

#[allow(dead_code)] // INTENT: issue #650 API consumed by later scrub routing.
pub(crate) fn read_mounted_content_scrub_block(
    store: &LocalObjectStore,
    inode_id: InodeId,
    record: &InodeRecord,
    target: MountedContentScrubReadTarget<'_>,
    pool: Option<&Pool>,
) -> Result<MountedContentScrubRead> {
    read_mounted_content_scrub_block_in_keyspace(
        store,
        inode_id,
        record,
        target,
        pool,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

pub(crate) fn read_mounted_content_scrub_block_in_keyspace(
    store: &LocalObjectStore,
    inode_id: InodeId,
    record: &InodeRecord,
    target: MountedContentScrubReadTarget<'_>,
    pool: Option<&Pool>,
    keyspace: FilesystemObjectKeyspace,
) -> Result<MountedContentScrubRead> {
    if record.inode_id != inode_id {
        return Err(FileSystemError::CorruptState {
            reason: "mounted content scrub authority inode record mismatch",
        });
    }

    match target {
        MountedContentScrubReadTarget::Inline => {
            read_mounted_inline_content_scrub_block(store, inode_id, record, pool, keyspace)
        }
        MountedContentScrubReadTarget::ContentChunk(chunk_ref) => {
            read_mounted_chunk_content_scrub_block(store, inode_id, chunk_ref, pool, keyspace)
        }
    }
}

fn read_mounted_inline_content_scrub_block(
    store: &LocalObjectStore,
    inode_id: InodeId,
    record: &InodeRecord,
    pool: Option<&Pool>,
    keyspace: FilesystemObjectKeyspace,
) -> Result<MountedContentScrubRead> {
    let key = keyspace.content(inode_id, record.data_version);
    let (encoded, receipt) = read_mounted_scrub_object_bytes(
        store,
        pool,
        key,
        "mounted content scrub authority missing inline content object",
    )?;
    let placement_evidence =
        mounted_scrub_placement_evidence(receipt.as_ref(), key, inode_id.get(), None)?;
    let (checksum_body, expected) = split_inline_checksum(&encoded)?;
    let checksum_evidence = MountedContentChecksumEvidence {
        layer: MountedContentChecksumLayer::InlineContentBody,
        expected,
        actual: checksum64(checksum_body),
        encoded_len: checksum_body.len() as u64,
    };
    if !checksum_evidence.matches_expected() {
        return Err(FileSystemError::CorruptState {
            reason: "mounted content scrub authority inline checksum mismatch",
        });
    }

    let content = decode_content(&encoded)?;
    if content.inode_id != inode_id {
        return Err(FileSystemError::CorruptState {
            reason: "mounted content scrub authority inline inode mismatch",
        });
    }
    if content.data_version != record.data_version {
        return Err(FileSystemError::CorruptState {
            reason: "mounted content scrub authority inline data version mismatch",
        });
    }
    if u64::try_from(content.bytes.len()).unwrap_or(u64::MAX) != record.size {
        return Err(FileSystemError::CorruptState {
            reason: "mounted content scrub authority inline size mismatch",
        });
    }

    Ok(MountedContentScrubRead {
        block_id: ScrubBlockId {
            inode_id: inode_id.get(),
            data_version: record.data_version,
            kind: ScrubBlockKind::InlineContent,
        },
        object_key: Some(key),
        plaintext_bytes: content.bytes,
        checksum_evidence,
        placement_evidence,
    })
}

fn read_mounted_chunk_content_scrub_block(
    store: &LocalObjectStore,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    pool: Option<&Pool>,
    keyspace: FilesystemObjectKeyspace,
) -> Result<MountedContentScrubRead> {
    if chunk_ref.is_hole() {
        return Ok(MountedContentScrubRead {
            block_id: ScrubBlockId {
                inode_id: inode_id.get(),
                data_version: chunk_ref.data_version,
                kind: ScrubBlockKind::ContentChunk {
                    chunk_index: chunk_ref.chunk_index,
                },
            },
            object_key: None,
            plaintext_bytes: vec![0_u8; chunk_ref.len as usize],
            checksum_evidence: MountedContentChecksumEvidence {
                layer: MountedContentChecksumLayer::SparseHole,
                expected: Some(IntegrityDigest64(0)),
                actual: IntegrityDigest64(0),
                encoded_len: 0,
            },
            placement_evidence: MountedContentPlacementEvidence::SparseHole,
        });
    }

    let key = keyspace.content_chunk(inode_id, chunk_ref.data_version, chunk_ref.chunk_index);
    let expected_generation = chunk_ref.placement_receipt_generation;
    if pool.is_some() && expected_generation == 0 {
        return Err(FileSystemError::ReceiptAuthorityMissing {
            object_key: key,
            expected_generation,
        });
    }
    let (encoded, receipt) = read_mounted_scrub_object_bytes(
        store,
        pool,
        key,
        "mounted content scrub authority missing content chunk object",
    )?;
    verify_scrub_chunk(inode_id, chunk_ref, key, &encoded, receipt.as_ref(), |canonical_key| {
        let canonical_key = keyspace.scope(canonical_key);
        if let Some(pool) = pool {
            Ok(pool.get_with_current_receipt(DeviceIoClass::Data, canonical_key)?.map(|(bytes, _)| bytes))
        } else {
            Ok(store.get(canonical_key)?)
        }
    })
}

pub(crate) fn verify_scrub_chunk(
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    key: ObjectKey,
    encoded: &[u8],
    receipt: Option<&PlacementReceipt>,
    canonical: impl FnOnce(ObjectKey) -> Result<Option<Vec<u8>>>,
) -> Result<MountedContentScrubRead> {
    let expected_generation = chunk_ref.placement_receipt_generation;
    let placement_evidence = mounted_scrub_placement_evidence(
        receipt,
        key,
        inode_id.get(),
        nonzero_receipt_generation(expected_generation),
    )?;
    let checksum_evidence = MountedContentChecksumEvidence {
        layer: MountedContentChecksumLayer::EncodedContentChunk,
        expected: Some(chunk_ref.checksum),
        actual: checksum64(encoded),
        encoded_len: encoded.len() as u64,
    };
    if !checksum_evidence.matches_expected() {
        return Err(FileSystemError::CorruptState {
            reason: "mounted content scrub authority chunk checksum mismatch",
        });
    }

    // The checksum used by the report was calculated over this exact
    // encoded slice. Preserve that comparison without hashing it twice.
    let validated = try_decode_checked_chunk(inode_id, chunk_ref, encoded, canonical)?;
    let (chunk, resolved_via_dedup) = validated.ok_or(FileSystemError::CorruptState {
        reason: "mounted content scrub authority chunk decode mismatch",
    })?;
    if !resolved_via_dedup
        && (chunk.inode_id != inode_id
            || chunk.data_version != chunk_ref.data_version
            || chunk.chunk_index != chunk_ref.chunk_index)
    {
        return Err(FileSystemError::CorruptState {
            reason: "mounted content scrub authority chunk identity mismatch",
        });
    }

    Ok(MountedContentScrubRead {
        block_id: ScrubBlockId {
            inode_id: inode_id.get(),
            data_version: chunk_ref.data_version,
            kind: ScrubBlockKind::ContentChunk {
                chunk_index: chunk_ref.chunk_index,
            },
        },
        object_key: Some(key),
        plaintext_bytes: chunk.bytes,
        checksum_evidence,
        placement_evidence,
    })
}

fn read_mounted_scrub_object_bytes(
    store: &LocalObjectStore,
    pool: Option<&Pool>,
    key: ObjectKey,
    missing_reason: &'static str,
) -> Result<(Vec<u8>, Option<PlacementReceipt>)> {
    let Some(pool) = pool else {
        return store
            .get(key)?
            .map(|bytes| (bytes, None))
            .ok_or(FileSystemError::CorruptState {
                reason: missing_reason,
            });
    };

    pool.get_with_current_receipt(DeviceIoClass::Data, key)?
        .map(|(bytes, receipt)| (bytes, Some(receipt)))
        .ok_or(FileSystemError::CorruptState {
            reason: missing_reason,
        })
}

fn nonzero_receipt_generation(generation: u64) -> Option<u64> {
    if generation == 0 {
        None
    } else {
        Some(generation)
    }
}

fn mounted_scrub_placement_evidence(
    receipt: Option<&PlacementReceipt>,
    key: ObjectKey,
    subject_id: u64,
    expected_generation: Option<u64>,
) -> Result<MountedContentPlacementEvidence> {
    let Some(receipt) = receipt else {
        return match expected_generation {
            Some(expected_generation) => Ok(MountedContentPlacementEvidence::ReceiptUnavailable {
                expected_generation: Some(expected_generation),
            }),
            None => Ok(MountedContentPlacementEvidence::ReceiptMissing {
                expected_generation: None,
            }),
        };
    };

    if let Some(expected_generation) = expected_generation {
        if receipt.generation != expected_generation {
            return Err(FileSystemError::ReceiptAuthorityStale {
                object_key: key,
                expected_generation,
                observed_generation: receipt.generation,
            });
        }
    }

    match expected_generation {
        Some(expected_generation) => {
            #[cfg(feature = "distributed-repair")]
            {
                Ok(MountedContentPlacementEvidence::ReceiptVerified {
                    generation: expected_generation,
                    placement_receipt_ref: receipt.shared_receipt_ref_for_subject(subject_id)?,
                })
            }
            #[cfg(not(feature = "distributed-repair"))]
            {
                let _ = subject_id;
                Ok(MountedContentPlacementEvidence::ReceiptObservedButUnbound {
                    generation: expected_generation,
                })
            }
        }
        None => Ok(MountedContentPlacementEvidence::ReceiptObservedButUnbound {
            generation: receipt.generation,
        }),
    }
}

pub(crate) fn read_content_from_store(
    store: &LocalObjectStore,
    inode_id: InodeId,
    record: &InodeRecord,
    pool: Option<&Pool>,
) -> Result<Vec<u8>> {
    let layout = read_content_layout_from_store(store, inode_id, record)?;
    match &layout {
        ContentLayout::Inline(content) => Ok(content.bytes.clone()),
        ContentLayout::Chunked(manifest) => {
            read_chunked_content(store, manifest, record.size, pool)
        }
    }
}

pub(crate) fn read_content_from_write_store<S: ContentWriteStore + ?Sized>(
    store: &S,
    inode_id: InodeId,
    record: &InodeRecord,
) -> Result<Vec<u8>> {
    let layout = read_content_layout_from_write_store(store, inode_id, record)?;
    match &layout {
        ContentLayout::Inline(content) => Ok(content.bytes.clone()),
        ContentLayout::Chunked(manifest) => {
            read_chunked_content_with(manifest, record.size, |chunk_inode_id, chunk_ref| {
                read_content_chunk_from_write_store(store, chunk_inode_id, chunk_ref)
            })
        }
    }
}

/// Strictly verified predecessor for the current mounted rewrite.
pub(crate) struct MountedPatchPredecessor {
    keyspace: FilesystemObjectKeyspace,
    inode_id: InodeId,
    data_version: u64,
    file_size: u64,
    layout: ContentLayout,
    implicit_empty: bool,
}

pub(crate) struct RetainedPatchManifest {
    predecessor: MountedPatchPredecessor,
    birth: RawProtectionIdentity,
    resize_confirmed: bool,
    resize_tail: Option<VerifiedBoundaryRow>,
    cold_allocation: Option<VerifiedColdAllocation>,
}

pub(crate) struct ColdAllocationRead {
    rows: Vec<ContentChunkRef>,
    births: Vec<(ObjectKey, RawReceiptIdentity)>,
    read: PreparedMemberReads,
}

struct VerifiedColdAllocation {
    births: Vec<(ObjectKey, RawReceiptIdentity)>,
    entries: Option<BTreeMap<ObjectKey, u64>>,
}

pub(crate) struct MirrorRangeBoundariesRead {
    data: [Option<CapturedChunkPredecessor>; 2],
    hole: Option<u64>,
}

impl MirrorRangeBoundariesRead {
    pub(crate) fn read(self, inode: InodeId) -> Option<BoundaryRows> {
        let mut data = [None, None];
        for (verified, plan) in data.iter_mut().zip(self.data) {
            if let Some(plan) = plan {
                *verified = Some(plan.read_mirror_boundary(inode)?);
            }
        }
        Some(BoundaryRows { data, hole: self.hole })
    }
}

pub(crate) struct ConfirmedManifestRowsRead {
    rows: [Option<(ContentChunkRef, RawReceiptIdentity)>; 2],
    read: PreparedMemberReads,
}

pub(crate) struct BoundaryRows {
    data: [Option<VerifiedBoundaryRow>; 2],
    hole: Option<u64>,
}
pub(crate) type BorrowedBoundaryRows<'a> = [Option<(&'a ContentChunkRef, &'a [u8])>; 2];

pub(crate) struct VerifiedBoundaryRow {
    row: ContentChunkRef,
    birth: RawProtectionIdentity,
    bytes: Vec<u8>,
}

impl RetainedPatchManifest {
    pub(crate) fn confirm_resize_manifest(
        &mut self, read: InitialPatchManifestRead, first_receipt: &PlacementReceipt,
    ) -> Result<()> {
        self.resize_confirmed = read.read_confirmed()?.is_some_and(|(observed, receipt)| {
            observed.birth == self.birth && &receipt == first_receipt
                && observed.predecessor.layout == self.predecessor.layout
        });
        Ok(())
    }

    pub(crate) fn read_cold_allocation(&mut self, plan: ColdAllocationRead, size: u64) -> Option<()> {
        let ContentLayout::Chunked(layout) = &self.predecessor.layout else { return None; };
        let inode = self.predecessor.inode_id;
        let grain = u64::from(layout.chunk_size);
        // Shrink shortens the new EOF row; growth extends the old EOF row.
        let shorter = size.min(layout.file_size);
        let tail = (size != layout.file_size && shorter % grain != 0).then_some(shorter / grain);
        let ColdAllocationRead { rows, births, read } = plan;
        let read = read.with_metadata_confirmation()?;
        // The extra read is the manifest's exact receipt and payload, not a row.
        let checked = read.read_map(None, |index, bytes, _| {
            let Some(row) = rows.get(index) else { return Some(None); };
            let (chunk, _) = try_validate_chunk_bytes_with_get(inode, row, &bytes, |_| Ok(None)).ok().flatten()?;
            Some((tail == Some(row.chunk_index)).then_some(chunk.bytes))
        })?;
        let mut resize_tail = None;
        for (index, result) in checked.into_iter().enumerate() {
            if let Some(mut bytes) = result.ok().flatten()? {
                let len = content_chunk_len(layout.chunk_size, size, rows[index].chunk_index).ok()?;
                bytes.resize(len as usize, 0);
                resize_tail = Some(VerifiedBoundaryRow {
                    row: rows[index].clone(), birth: RawProtectionIdentity::Singleton(births[index].1), bytes,
                });
            }
        }
        let entries = crate::allocation::content_allocation_entries_for_layout(inode, &self.predecessor.layout)
            .ok()?.into_iter().map(|(key, len)| (self.predecessor.keyspace.scope(key), len)).collect();
        self.cold_allocation = Some(VerifiedColdAllocation { births, entries: Some(entries) });
        self.resize_tail = resize_tail;
        Some(())
    }

    pub(crate) fn read_warm_resize_tail(&mut self, plan: ConfirmedManifestRowsRead, size: u64) -> Option<()> {
        let [Some(tail), None] = plan.read(self.predecessor.inode_id)?.data else { return None; };
        self.retain_resize_tail(tail, size)
    }

    pub(crate) fn read_mirror_resize_tail(&mut self, plan: CapturedChunkPredecessor, size: u64) -> Option<()> {
        let tail = plan.read_mirror_boundary(self.predecessor.inode_id)?;
        self.retain_resize_tail(tail, size)
    }

    fn retain_resize_tail(&mut self, mut tail: VerifiedBoundaryRow, size: u64) -> Option<()> {
        let len = content_chunk_len(self.predecessor.layout.write_chunk_size(), size, tail.row.chunk_index).ok()?;
        tail.bytes.resize(len as usize, 0);
        self.resize_tail = Some(tail);
        self.resize_confirmed = true;
        Some(())
    }
}

impl ConfirmedManifestRowsRead {
    pub(crate) fn read(self, inode: InodeId) -> Option<BoundaryRows> {
        let Self { rows, read } = self;
        // The parent is appended to the batch. Its exact first receipt binds
        // the payload; confirm it again after reading before accepting any row.
        let mut checked = read.read_map(None, |index, bytes, _| {
            let (row, _) = rows.get(index)?.as_ref()?;
            let (chunk, _) = try_validate_chunk_bytes_with_get(inode, row, &bytes, |_| Ok(None))
                .ok().flatten()?;
            Some(chunk.bytes)
        })?;
        let _ = checked.pop()?.ok()?;
        let mut checked = checked.into_iter();
        let mut edges = [None, None];
        for (edge, (row, birth)) in edges.iter_mut().zip(rows.into_iter().flatten()) {
            let bytes = checked.next()?.ok()??;
            *edge = Some(VerifiedBoundaryRow { row, birth: RawProtectionIdentity::Singleton(birth), bytes });
        }
        checked.next().is_none().then_some(BoundaryRows { data: edges, hole: None })
    }
}

pub(crate) struct PatchManifestRead {
    birth: RawProtectionIdentity,
    keyspace: FilesystemObjectKeyspace,
    record: InodeRecord,
}

pub(crate) struct InitialPatchManifestRead {
    manifest: PatchManifestRead,
    read: PreparedMemberMetadata,
}

pub(crate) struct MirrorWriteManifestRead {
    manifest: PatchManifestRead,
    read: PreparedMirrorMetadata,
}

impl MirrorWriteManifestRead {
    pub(crate) fn read(self) -> Result<Option<RetainedPatchManifest>> {
        self.read.read().map(|bytes| self.manifest.verify_layout(&bytes)).transpose()
    }
}

impl InitialPatchManifestRead {
    pub(crate) fn read(self) -> Result<Option<(RetainedPatchManifest, PlacementReceipt)>> {
        let Some((bytes, receipt)) = self.read.read()? else {
            return Ok(None);
        };
        Ok(Some((self.manifest.verify_layout(&bytes)?, receipt)))
    }

    pub(crate) fn read_for_direct_io(self) -> Result<Option<RetainedPatchManifest>> {
        Ok(self.read_confirmed()?.map(|(manifest, _)| manifest))
    }

    pub(crate) fn read_confirmed(self) -> Result<Option<(RetainedPatchManifest, PlacementReceipt)>> {
        let Some((bytes, receipt)) = self.read.read_with_receipt_confirmation()? else {
            return Ok(None);
        };
        Ok(Some((self.manifest.verify_layout(&bytes)?, receipt)))
    }
}

impl PatchManifestRead {
    fn verify_layout(self, bytes: &[u8]) -> Result<RetainedPatchManifest> {
        let inode_id = self.record.inode_id;
        let layout = decode_and_validate_content_layout(inode_id, &self.record, bytes)?;
        Ok(RetainedPatchManifest {
            predecessor: MountedPatchPredecessor {
                keyspace: self.keyspace,
                inode_id,
                data_version: self.record.data_version,
                file_size: self.record.size,
                layout,
                implicit_empty: false,
            },
            birth: self.birth,
            resize_confirmed: false,
            resize_tail: None,
            cold_allocation: None,
        })
    }
}

impl MountedPatchPredecessor {
    /// Reconcile the buffered admission quote with the authenticated map.
    /// Only an unmaterialized file may change its native record size.
    pub(crate) fn select_claim_grain(&mut self, grain: u32) -> Result<()> {
        if grain == self.layout.write_chunk_size() {
            return Ok(());
        }
        if grain != self.layout.grant_write_grain() {
            return Err(FileSystemError::CorruptState {
                reason: "buffered claim grain disagrees with selected file records",
            });
        }
        // grant_write_grain differs from the selected grain only for an
        // empty chunk map. The immutable predecessor itself is never rewritten.
        if let ContentLayout::Chunked(m) = &mut self.layout {
            m.chunk_size = grain;
        }
        Ok(())
    }

    pub(crate) fn layout(&self) -> &ContentLayout {
        &self.layout
    }

    pub(crate) fn into_layout(self) -> ContentLayout {
        self.layout
    }

    pub(crate) fn is_implicit_empty(&self) -> bool {
        self.implicit_empty
    }
}

/// Bounded, mount-local evidence for publication, never for a user read.
/// The exact chunk reference includes the expected receipt generation and
/// plaintext length. The Pool's witness binds the selected physical births.
#[derive(Debug, Default)]
pub(crate) struct PublicationChunkEvidence {
    verified: HashMap<ObjectKey, (ContentChunkRef, RawReceiptIdentity)>,
    sealed: HashMap<ObjectKey, (ContentChunkRef, RawReceiptIdentity)>,
}

const MAX_VERIFIED_CHUNKS: usize = 8_192;

impl PublicationChunkEvidence {
    fn remember(
        entries: &mut HashMap<ObjectKey, (ContentChunkRef, RawReceiptIdentity)>,
        key: ObjectKey,
        reference: &ContentChunkRef,
        birth: RawReceiptIdentity,
    ) {
        if entries.len() >= MAX_VERIFIED_CHUNKS && !entries.contains_key(&key) {
            entries.clear();
        }
        entries.insert(key, (reference.clone(), birth));
    }

    pub(crate) fn record_checked_batch(&mut self, write: &mut ContentWriteOutcome) {
        for (key, reference, birth) in write.checked_batch_chunks.drain(..) {
            Self::remember(&mut self.sealed, key, &reference, birth);
        }
    }

    pub(crate) fn verify(
        &mut self,
        reader: &MountedContentReadAuthority<'_>,
        inode_id: InodeId,
        reference: &ContentChunkRef,
        retained: bool,
    ) -> Result<()> {
        let key = reader.keyspace.content_chunk(
            inode_id,
            reference.data_version,
            reference.chunk_index,
        );
        let witness = reader.pool.raw_receipt_identity(DeviceIoClass::Data, key);
        let sealed = self.sealed.remove(&key);
        if let Some(witness) = witness {
            if sealed.as_ref().is_some_and(|(checked_ref, checked_birth)|
                checked_ref == reference && *checked_birth == witness
            ) {
                Self::remember(&mut self.verified, key, reference, witness);
                return Ok(());
            }
            if retained && self.verified.get(&key).is_some_and(|(checked_ref, checked_birth)|
                checked_ref == reference && *checked_birth == witness
            ) {
                return Ok(());
            }
        }
        let (_, redirect) = reader.read_chunk_with_redirect(inode_id, reference)?;
        // A redirect also depends on an independently placed canonical
        // object. Keep both reads strict rather than retaining partial evidence.
        if let Some(witness) = witness.filter(|_| !redirect && !reference.is_hole()) {
            Self::remember(&mut self.verified, key, reference, witness);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct ContentVerificationWorkers {
    budget: WorkerBudget,
    pool: std::sync::OnceLock<Option<rayon::ThreadPool>>,
}

impl ContentVerificationWorkers {
    pub(crate) fn new(budget: WorkerBudget) -> Self {
        Self {
            budget,
            pool: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn admit(&self) -> Option<(&rayon::ThreadPool, WorkerPermit)> {
        let permit = self.budget.try_reserve(2)?;
        let pool = self
            .pool
            .get_or_init(|| {
                if std::thread::available_parallelism().ok()?.get() < 2 {
                    return None;
                }
                rayon::ThreadPoolBuilder::new()
                    .num_threads(2)
                    .thread_name(|id| format!("tidefs-content-verify-{id}"))
                    .build()
                    .ok()
            })
            .as_ref()?;
        Some((pool, permit))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BufferedManifestKey {
    dataset: FilesystemObjectKeyspace,
    view: u64,
    inode: InodeId,
    birth: tidefs_types_vfs_core::Generation,
    version: u64,
    size: u64,
    selected: RawReceiptIdentity,
}

/// One slot owned by the imported Pool, not by each open file or mount.
/// Retention does not pin the member or grant access to data chunks.
#[derive(Debug, Default)]
pub(crate) struct BufferedReadManifest {
    entry: Option<RetainedBufferedManifest>,
}

#[derive(Debug)]
struct RetainedBufferedManifest {
    key: BufferedManifestKey,
    manifest: ContentManifestObject,
    // Drop the chunk table before returning its credit or the host slot.
    _charge: BufferedManifestCharge,
}

impl BufferedReadManifest {
    const MAX_ENTRY_BYTES: usize = 32 * 1024;

    pub(crate) fn release_dataset(&mut self, dataset: DatasetId) {
        if self.entry.as_ref().is_some_and(|entry| entry.key.dataset.dataset_id() == dataset) {
            self.entry = None;
        }
    }

    pub(crate) fn read_range(
        &mut self,
        reader: &MountedContentReadAuthority<'_>,
        budget: &Governor,
        view: u64,
        record: &InodeRecord,
        offset: u64,
        len: usize,
    ) -> Result<Option<Vec<u8>>> {
        let inode = record.inode_id;
        let object = reader.keyspace.scope(content_object_key_for_version(inode, record.data_version));
        let selected = || reader.pool.raw_receipt_identity(DeviceIoClass::Data, object);
        let Some(identity) = selected() else {
            self.entry = None;
            return Ok(None);
        };
        let key = BufferedManifestKey {
            dataset: reader.keyspace, view, inode, birth: record.generation,
            version: record.data_version, size: record.size, selected: identity,
        };
        let read = |manifest: &ContentManifestObject| {
            read_manifest_range(manifest, offset, len, |ino, row| reader.read_chunk(ino, row))
        };
        if let Some(retained) = &self.entry {
            if retained.key == key {
                return read(&retained.manifest).map(Some);
            }
        }
        self.entry = None;
        let observed = reader.pool.get_with_current_receipt_and_stored_checksum(DeviceIoClass::Data, object)?;
        let (bytes, direct) = match observed {
            // A checksum witness is only carried by a checked plain raw slot.
            // The predecessor recovery route has no witness for the index slot.
            Some((bytes, _, checksum)) => (Some(bytes), checksum.is_some()),
            None => (None, false),
        };
        let layout = decode_content_layout_or_implicit_empty(inode, record, bytes)?;
        if let ContentLayout::Chunked(manifest) = layout {
            let data = read(&manifest)?;
            let charge = manifest.chunks.capacity().checked_mul(std::mem::size_of::<ContentChunkRef>())
                .and_then(|bytes| bytes.checked_add(std::mem::size_of::<RetainedBufferedManifest>()))
                .filter(|&bytes| bytes <= Self::MAX_ENTRY_BYTES);
            if let Some(bytes) = charge.filter(|_| direct && selected() == Some(identity)) {
                let dataset = (*reader.keyspace.dataset_id().as_bytes()).into();
                if let Some(charge) = budget.admit_buffered_manifest(dataset, bytes as u64) {
                    self.entry = Some(RetainedBufferedManifest {
                        key,
                        manifest,
                        _charge: charge,
                    });
                }
            }
            return Ok(Some(data));
        }
        reader.read_range(&layout, offset, len).map(Some)
    }
}

pub(crate) struct MountedContentReadAuthority<'a> {
    pool: &'a Pool,
    keyspace: FilesystemObjectKeyspace,
}

impl<'a> MountedContentReadAuthority<'a> {
    #[cfg(any(test, feature = "replication-io"))]
    pub(crate) fn new(pool: &'a Pool) -> Self {
        Self::for_dataset(pool, tidefs_pool_runtime::ROOT_DATASET_ID)
    }

    pub(crate) fn for_dataset(pool: &'a Pool, dataset_id: DatasetId) -> Self {
        Self {
            pool,
            keyspace: FilesystemObjectKeyspace::new(dataset_id),
        }
    }

    pub(crate) fn read_current_object(
        &self,
        key: ObjectKey,
    ) -> Result<Option<(Vec<u8>, PlacementReceipt)>> {
        Ok(self
            .pool
            .get_with_current_receipt(DeviceIoClass::Data, self.keyspace.scope(key))?)
    }

    pub(crate) fn read_layout(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
    ) -> Result<ContentLayout> {
        read_content_layout_from_pool_in_keyspace(self.pool, inode_id, record, self.keyspace)
    }

    pub(crate) fn read_patch_predecessor(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
    ) -> Result<MountedPatchPredecessor> {
        let key = content_object_key_for_version(inode_id, record.data_version);
        let bytes = self.read_current_object(key)?.map(|(bytes, _)| bytes);
        // A missing zero-byte body is represented by a synthetic manifest
        // for data planning. Do not mistake that layout for stored debt.
        let implicit_empty = bytes.is_none()
            && record.size == 0
            && self.pool.absent_data_has_no_raw_retirement(self.keyspace.scope(key));
        Ok(MountedPatchPredecessor {
            keyspace: self.keyspace,
            inode_id,
            data_version: record.data_version,
            file_size: record.size,
            layout: decode_content_layout_or_implicit_empty(inode_id, record, bytes)?,
            implicit_empty,
        })
    }

    pub(crate) fn reuse_patch_predecessor(
        &self,
        inode: InodeId,
        record: &InodeRecord,
        retained: RetainedPatchManifest,
    ) -> Option<MountedPatchPredecessor> {
        self.current_patch_layout(inode, record, &retained)?;
        Some(retained.predecessor)
    }

    pub(crate) fn current_patch_layout<'manifest>(
        &self,
        inode: InodeId,
        record: &InodeRecord,
        retained: &'manifest RetainedPatchManifest,
    ) -> Option<&'manifest ContentLayout> {
        let predecessor = &retained.predecessor;
        if predecessor.keyspace != self.keyspace || predecessor.inode_id != inode
            || predecessor.data_version != record.data_version || predecessor.file_size != record.size
        {
            return None;
        }
        let key = self.keyspace.scope(content_object_key_for_version(inode, record.data_version));
        (self.pool.raw_protection_identity(DeviceIoClass::Data, key).as_ref() == Some(&retained.birth))
            .then_some(&predecessor.layout)
    }

    pub(crate) fn capture_aligned_resize_confirmation(
        &self, record: &InodeRecord, size: u64, retained: &RetainedPatchManifest,
    ) -> Option<InitialPatchManifestRead> {
        let ContentLayout::Chunked(layout) = self.current_patch_layout(record.inode_id, record, retained)? else {
            return None;
        };
        // The smaller endpoint determines whether a boundary chunk changes length.
        if size == record.size || size.min(record.size) % u64::from(layout.chunk_size) != 0 {
            return None;
        }
        self.prepare_initial_patch_manifest(record).ok().flatten()
    }

    pub(crate) fn confirm_mirror_aligned_shrink(
        &self, record: &InodeRecord, size: u64, retained: &mut RetainedPatchManifest,
    ) -> Option<()> {
        let ContentLayout::Chunked(layout) = self.current_patch_layout(record.inode_id, record, retained)? else {
            return None;
        };
        if size == 0 || size >= record.size || size % u64::from(layout.chunk_size) != 0 {
            return None;
        }
        // The strict mirror read observed both payloads and reread both
        // receipts. No inherited chunk changes length in this shrink.
        retained.resize_confirmed = true;
        Some(())
    }

    pub(crate) fn capture_mirror_shrink_tail(
        &self, record: &InodeRecord, size: u64, retained: &RetainedPatchManifest,
    ) -> Option<CapturedChunkPredecessor> {
        let ContentLayout::Chunked(layout) = self.current_patch_layout(record.inode_id, record, retained)? else {
            return None;
        };
        let grain = u64::from(layout.chunk_size);
        if size == 0 || size >= record.size || grain != u64::from(content_chunk_size()) || size % grain == 0 {
            return None;
        }
        let row = find_chunk_in_manifest(layout, size / grain).filter(|row| !row.is_hole())?;
        self.capture_mirror_file_chunk(record.inode_id, row).ok().flatten()
    }

    pub(crate) fn current_whole_chunk_punch_layout<'manifest>(
        &self,
        record: &InodeRecord,
        retained: &'manifest RetainedPatchManifest,
        offset: u64,
        length: u64,
    ) -> Option<&'manifest ContentLayout> {
        let layout = self.current_patch_layout(record.inode_id, record, retained)?;
        let ContentLayout::Chunked(manifest) = layout else { return None; };
        let grain = u64::from(manifest.chunk_size);
        punch_covers_whole_chunks(offset, length, record.size, grain).then_some(layout)
    }

    pub(crate) fn current_confirmed_resize_layout<'manifest>(
        &self, record: &InodeRecord, retained: &'manifest RetainedPatchManifest,
    ) -> Option<&'manifest ContentLayout> {
        let layout = self.current_patch_layout(record.inode_id, record, retained)?;
        if retained.resize_confirmed || retained.cold_allocation.as_ref().is_some_and(|allocation| {
            self.cold_allocation_births_current(allocation)
        }) {
            return Some(layout);
        }
        None
    }

    pub(crate) fn prepare_initial_patch_manifest(
        &self,
        base: &InodeRecord,
    ) -> Result<Option<InitialPatchManifestRead>> {
        let key = self.keyspace.scope(content_object_key_for_version(base.inode_id, base.data_version));
        let Some((birth, read)) = self.pool.prepare_current_member_metadata(key)? else { return Ok(None); };
        Ok(Some(InitialPatchManifestRead {
            manifest: PatchManifestRead { birth: RawProtectionIdentity::Singleton(birth), keyspace: self.keyspace, record: base.clone() },
            read,
        }))
    }

    pub(crate) fn prepare_mirror_write_manifest(
        &self, base: &InodeRecord,
    ) -> Result<Option<MirrorWriteManifestRead>> {
        let key = self.keyspace.scope(content_object_key_for_version(base.inode_id, base.data_version));
        let Some((birth, read)) = self.pool.prepare_current_mirror_metadata(key)? else { return Ok(None); };
        Ok(Some(MirrorWriteManifestRead {
            manifest: PatchManifestRead { birth, keyspace: self.keyspace, record: base.clone() },
            read,
        }))
    }

    pub(crate) fn capture_mirror_sync_seeds(
        &self, base: &InodeRecord, retained: &RetainedPatchManifest, first: u64, second: Option<u64>,
    ) -> Result<Option<CapturedChunkPredecessors>> {
        let inode = base.inode_id;
        let Some(ContentLayout::Chunked(layout)) = self.current_patch_layout(inode, base, retained) else {
            return Ok(None);
        };
        if layout.chunk_size != content_chunk_size() {
            return Ok(None);
        }
        let capture = |index| -> Result<Option<CapturedChunkPredecessor>> {
            let Some(row) = find_chunk_in_manifest(layout, index).filter(|row| !row.is_hole()) else {
                let len = content_chunk_len(layout.chunk_size, layout.file_size, index)? as usize;
                return Ok(Some(CapturedChunkPredecessor::Hole { index, len }));
            };
            self.capture_mirror_file_chunk(inode, row)
        };
        let Some(left) = capture(first)? else { return Ok(None); };
        let Some(second) = second else {
            return Ok(matches!(left, CapturedChunkPredecessor::Materialized { .. })
                .then_some(CapturedChunkPredecessors::One(left)));
        };
        let Some(right) = capture(second)? else { return Ok(None); };
        if matches!((&left, &right), (CapturedChunkPredecessor::Hole { .. }, CapturedChunkPredecessor::Hole { .. })) {
            return Ok(None);
        }
        Ok(Some(CapturedChunkPredecessors::MirrorPair(Box::new([left, right]))))
    }

    fn capture_mirror_file_chunk(
        &self, inode: InodeId, row: &ContentChunkRef,
    ) -> Result<Option<CapturedChunkPredecessor>> {
        if row.placement_receipt_generation == 0 {
            return Ok(None);
        }
        let key = self.keyspace.content_chunk(inode, row.data_version, row.chunk_index);
        let Some((birth, read)) = self.pool.prepare_current_mirror_file_chunk(key, plain_content_frame_len(row))? else {
            return Ok(None);
        };
        Ok(Some(CapturedChunkPredecessor::Materialized {
            reference: row.clone(), birth, payload: PredecessorChunkPayload::Mirror(Box::new(read)),
        }))
    }

    pub(crate) fn capture_mirror_range_boundaries(
        &self, record: &InodeRecord, retained: &RetainedPatchManifest, offset: u64, length: u64,
    ) -> Option<MirrorRangeBoundariesRead> {
        let inode = record.inode_id;
        let ContentLayout::Chunked(layout) = self.current_patch_layout(inode, record, retained)? else {
            return None;
        };
        let effective = length.min(record.size.saturating_sub(offset));
        let [Some(first), second] = punch_boundary_indices(offset, effective, record.size, u64::from(layout.chunk_size))? else {
            return None;
        };
        let mut data = [None, None];
        let mut hole = None;
        for (slot, index) in data.iter_mut().zip([Some(first), second]) {
            let Some(index) = index else { continue; };
            let Some(row) = find_chunk_in_manifest(layout, index).filter(|row| !row.is_hole()) else {
                // Only the exact manifest can supply absence. Keep the
                // single-hole and all-hole cases on ordinary admission.
                if second.is_none() || hole.replace(index).is_some() {
                    return None;
                }
                continue;
            };
            if row.len != content_chunk_len(layout.chunk_size, record.size, index).ok()? {
                return None;
            }
            *slot = Some(self.capture_mirror_file_chunk(inode, row).ok().flatten()?);
        }
        Some(MirrorRangeBoundariesRead { data, hole })
    }

    pub(crate) fn capture_cold_allocation(
        &self,
        record: &InodeRecord,
        retained: &RetainedPatchManifest,
        receipt: &PlacementReceipt,
    ) -> Option<ColdAllocationRead> {
        let inode = record.inode_id;
        let ContentLayout::Chunked(layout) = self.current_patch_layout(inode, record, retained)? else { return None; };
        // The member plan has room for seven data rows and their parent.
        let mut rows = Vec::new();
        let mut births = Vec::new();
        let mut keys = Vec::new();
        for row in layout.chunks.iter().filter(|row| !row.is_hole()) {
            if rows.len() == 7 || row.placement_receipt_generation == 0 {
                return None;
            }
            let key = self.keyspace.content_chunk(inode, row.data_version, row.chunk_index);
            let birth = self.pool.raw_receipt_identity(DeviceIoClass::Data, key)?;
            keys.push((key, row.placement_receipt_generation, plain_content_frame_len(row)));
            births.push((key, birth));
            rows.push(row.clone());
        }
        let read = self.pool.prepare_member_reads_with_metadata(&keys, receipt).ok().flatten()?;
        Some(ColdAllocationRead { rows, births, read })
    }

    pub(crate) fn take_current_cold_allocation(
        &self,
        record: &InodeRecord,
        retained: &mut RetainedPatchManifest,
    ) -> Option<BTreeMap<ObjectKey, u64>> {
        self.current_patch_layout(record.inode_id, record, retained)?;
        let allocation = retained.cold_allocation.as_mut()?;
        if !self.cold_allocation_births_current(allocation) {
            return None;
        }
        allocation.entries.take()
    }

    fn cold_allocation_births_current(&self, allocation: &VerifiedColdAllocation) -> bool {
        allocation.births.iter().all(|&(key, birth)| {
            self.pool.raw_receipt_identity(DeviceIoClass::Data, key) == Some(birth)
        })
    }

    pub(crate) fn capture_warm_resize_tail(
        &self,
        record: &InodeRecord,
        size: u64,
        retained: &RetainedPatchManifest,
        receipt: &PlacementReceipt,
    ) -> Option<ConfirmedManifestRowsRead> {
        let inode = record.inode_id;
        let ContentLayout::Chunked(layout) = self.current_patch_layout(inode, record, retained)? else {
            return None;
        };
        let grain = u64::from(layout.chunk_size);
        let shorter = size.min(record.size);
        if grain != u64::from(content_chunk_size()) || size == record.size || shorter % grain == 0 {
            return None;
        }
        self.capture_confirmed_manifest_rows(layout, record, [Some(shorter / grain), None], receipt)
    }

    pub(crate) fn capture_punch_edges(
        &self, record: &InodeRecord, retained: &RetainedPatchManifest,
        offset: u64, length: u64, receipt: &PlacementReceipt,
    ) -> Option<ConfirmedManifestRowsRead> {
        let ContentLayout::Chunked(layout) = self.current_patch_layout(record.inode_id, record, retained)? else {
            return None;
        };
        let grain = u64::from(layout.chunk_size);
        let available = record.size.saturating_sub(offset);
        let indices = punch_boundary_indices(offset, length.min(available), record.size, grain)?;
        self.capture_confirmed_manifest_rows(layout, record, indices, receipt)
    }

    fn capture_confirmed_manifest_rows(
        &self, layout: &ContentManifestObject, record: &InodeRecord, indices: [Option<u64>; 2],
        receipt: &PlacementReceipt,
    ) -> Option<ConfirmedManifestRowsRead> {
        let inode = record.inode_id;
        let mut rows = [None, None];
        let mut keys = [(receipt.object_key, 0, 0); 2];
        let mut len = 0;
        for index in indices.into_iter().flatten() {
            let row = find_chunk_in_manifest(layout, index).filter(|row| !row.is_hole())?;
            if row.placement_receipt_generation == 0
                || row.len != content_chunk_len(layout.chunk_size, record.size, index).ok()?
            {
                return None;
            }
            let key = self.keyspace.content_chunk(inode, row.data_version, index);
            let birth = self.pool.raw_receipt_identity(DeviceIoClass::Data, key)?;
            rows[len] = Some((row.clone(), birth));
            keys[len] = (key, row.placement_receipt_generation, plain_content_frame_len(row));
            len += 1;
        }
        let read = self.pool.prepare_member_reads_with_metadata(&keys[..len], receipt)
            .ok().flatten()?.with_metadata_confirmation()?;
        Some(ConfirmedManifestRowsRead { rows, read })
    }

    pub(crate) fn current_resize_tail<'manifest>(
        &self,
        record: &InodeRecord,
        retained: &'manifest RetainedPatchManifest,
    ) -> Option<(&'manifest ContentChunkRef, &'manifest [u8])> {
        self.current_patch_layout(record.inode_id, record, retained)?;
        self.current_boundary_row(record.inode_id, retained.resize_tail.as_ref()?)
    }

    fn current_boundary_row<'row>(
        &self, inode: InodeId, row: &'row VerifiedBoundaryRow,
    ) -> Option<(&'row ContentChunkRef, &'row [u8])> {
        let key = self.keyspace.content_chunk(inode, row.row.data_version, row.row.chunk_index);
        (self.pool.raw_protection_identity(DeviceIoClass::Data, key).as_ref() == Some(&row.birth))
            .then_some((&row.row, row.bytes.as_slice()))
    }

    pub(crate) fn current_punch_edges<'edge>(
        &self, record: &InodeRecord, retained: &'edge RetainedPatchManifest,
        edges: &'edge BoundaryRows, offset: u64, length: u64,
    ) -> Option<(&'edge ContentLayout, BorrowedBoundaryRows<'edge>)> {
        let layout = self.current_patch_layout(record.inode_id, record, retained)?;
        let ContentLayout::Chunked(manifest) = layout else { return None; };
        let indices = punch_boundary_indices(offset, length, record.size, u64::from(manifest.chunk_size))?;
        let mut verified = [None, None];
        for ((slot, expected), edge) in verified.iter_mut().zip(indices).zip(&edges.data) {
            match (expected, edge) {
                (Some(index), Some(edge)) if find_chunk_in_manifest(manifest, index)? == &edge.row => {
                    *slot = Some(self.current_boundary_row(record.inode_id, edge)?);
                }
                (Some(index), None) if edges.hole == Some(index)
                    && find_chunk_in_manifest(manifest, index).is_none_or(ContentChunkRef::is_hole) => {}
                (None, None) => {}
                _ => return None,
            }
        }
        Some((layout, verified))
    }

    pub(crate) fn capture_chunk_predecessors(
        &self,
        inode: InodeId,
        base: &InodeRecord,
        index: u64,
        second: Option<u64>,
        covered: Option<u64>,
        initial: Option<(RetainedPatchManifest, PlacementReceipt)>,
    ) -> Result<Option<CapturedChunkPredecessors>> {
        let manifest_key = content_object_key_for_version(inode, base.data_version);
        let initial = initial.and_then(|(manifest, receipt)| {
            self.reuse_patch_predecessor(inode, base, manifest).map(|p| (p.layout, receipt))
        });
        let (layout, manifest_receipt) = if let Some((layout, receipt)) = initial {
            (layout, Some(receipt))
        } else if covered.is_some() {
            // Fall back without reading the fully replaced side.
            return Ok(None);
        } else if second.is_some() {
            let Some((bytes, receipt)) = self.read_current_object(manifest_key)? else {
                return Err(FileSystemError::CorruptState {
                    reason: "file-like inode is missing its versioned content object",
                });
            };
            (decode_and_validate_content_layout(inode, base, &bytes)?, Some(receipt))
        } else {
            (self.read_layout(inode, base)?, None)
        };
        let ContentLayout::Chunked(layout) = layout else {
            return Ok(None);
        };
        let grain = content_chunk_size();
        if layout.chunk_size != grain {
            return Ok(None);
        }
        // A live allocation identity does not verify its bytes. When the
        // manifest fits, reread it under the same lease as the chunks.
        let manifest = || {
            let receipt = manifest_receipt.as_ref().filter(|receipt| receipt.payload_len <= DETACHED_MEMBER_METADATA_LIMIT)?;
            let key = self.keyspace.scope(manifest_key);
            let birth = self.pool.raw_receipt_identity(DeviceIoClass::Data, key)?;
            Some((receipt, PatchManifestRead {
                birth: RawProtectionIdentity::Singleton(birth), keyspace: self.keyspace, record: base.clone(),
            }))
        };
        if let Some(second) = second {
            // Choose both predecessors from the same verified manifest.
            if !self.pool.has_single_raw_checkpoint_inventory() {
                return Ok(None);
            }
            if let Some(full) = covered {
                let Some((metadata, manifest)) = manifest() else { return Ok(None); };
                let partial = if full == index { second } else { index };
                let replaced = CapturedChunkPredecessor::Replaced { index: full };
                if find_chunk_in_manifest(&layout, partial).is_none_or(ContentChunkRef::is_hole) {
                    let len = content_chunk_len(grain, layout.file_size, partial)? as usize;
                    let hole = CapturedChunkPredecessor::Hole { index: partial, len };
                    let Some(read) = self.pool.prepare_member_reads_with_metadata(&[], metadata)? else { return Ok(None); };
                    let (left, right) = if full == index { (replaced, hole) } else { (hole, replaced) };
                    return Ok(Some(CapturedChunkPredecessors::ManifestOnly { left, right: Some(right), read, manifest }));
                }
                return self.capture_chunk_with_manifest(&layout, inode, partial, Some(replaced), metadata, manifest);
            }
            let Some(right) = find_chunk_in_manifest(&layout, second).filter(|r| !r.is_hole()) else {
                let len = content_chunk_len(grain, layout.file_size, second)? as usize;
                if find_chunk_in_manifest(&layout, index).is_none_or(ContentChunkRef::is_hole) {
                    // Neither chunk has bytes to read. Only a verified
                    // manifest can authorize both holes.
                    if let Some((metadata, manifest)) = manifest() {
                        if let Some(read) = self.pool.prepare_member_reads_with_metadata(&[], metadata)? {
                            return Ok(Some(CapturedChunkPredecessors::ManifestOnly {
                                left: CapturedChunkPredecessor::Hole { index, len: grain as usize },
                                right: Some(CapturedChunkPredecessor::Hole { index: second, len }), read, manifest,
                            }));
                        }
                    }
                    return Ok(None);
                }
                if let Some((metadata, manifest)) = manifest() {
                    if let Some(plan) = self.capture_chunk_with_manifest(
                        &layout, inode, index, Some(CapturedChunkPredecessor::Hole { index: second, len }), metadata, manifest,
                    )? {
                        return Ok(Some(plan));
                    }
                }
                let Some(left) = self.capture_chunk_from_layout(inode, &layout, index, true)? else {
                    return Ok(None);
                };
                let hole = CapturedChunkPredecessor::Hole { index: second, len };
                return Ok(Some(CapturedChunkPredecessors::Mixed(left, hole)));
            };
            if let Some(left) = find_chunk_in_manifest(&layout, index).filter(|r| !r.is_hole()) {
                let keys = [left, right].map(|row| self.keyspace.scope(content_chunk_object_key_for_version(
                    inode, row.data_version, row.chunk_index,
                )));
                let [Some(left_birth), Some(right_birth)] = keys.map(|key| self.pool.raw_receipt_identity(DeviceIoClass::Data, key)) else {
                    return Ok(None);
                };
                let [left_key, right_key] = keys;
                let reads = [
                    (left_key, left.placement_receipt_generation, plain_content_frame_len(left)),
                    (right_key, right.placement_receipt_generation, plain_content_frame_len(right)),
                ];
                if let Some((metadata, manifest)) = manifest() {
                    if let Some(read) = self.pool.prepare_member_reads_with_metadata(&reads, metadata)? {
                        return Ok(Some(CapturedChunkPredecessors::LeasedPair {
                            rows: [(left.clone(), left_birth), (right.clone(), right_birth)],
                            read,
                            manifest: Some(manifest),
                        }));
                    }
                }
                return Ok(self.pool.prepare_member_reads(&reads)?.map(|read| CapturedChunkPredecessors::LeasedPair {
                    rows: [(left.clone(), left_birth), (right.clone(), right_birth)], read, manifest: None,
                }));
            }
            if let Some((metadata, manifest)) = manifest() {
                if let Some(plan) = self.capture_chunk_with_manifest(
                    &layout, inode, second, Some(CapturedChunkPredecessor::Hole { index, len: grain as usize }), metadata, manifest,
                )? {
                    return Ok(Some(plan));
                }
            }
            let Some(right) = self.capture_chunk_from_layout(inode, &layout, second, true)? else {
                return Ok(None);
            };
            let hole = CapturedChunkPredecessor::Hole { index, len: grain as usize };
            return Ok(Some(CapturedChunkPredecessors::Mixed(hole, right)));
        }
        if let Some((metadata, manifest)) = manifest() {
            let len = content_chunk_len(grain, layout.file_size, index)?;
            if find_chunk_in_manifest(&layout, index).is_none_or(ContentChunkRef::is_hole) {
                if let Some(read) = self.pool.prepare_member_reads_with_metadata(&[], metadata)? {
                    return Ok(Some(CapturedChunkPredecessors::ManifestOnly {
                        left: CapturedChunkPredecessor::Hole { index, len: len as usize }, right: None, read, manifest,
                    }));
                }
            } else if let Some(plan) = self.capture_chunk_with_manifest(
                &layout, inode, index, None, metadata, manifest,
            )? {
                return Ok(Some(plan));
            }
        }
        Ok(self.capture_chunk_from_layout(inode, &layout, index, false)?.map(CapturedChunkPredecessors::One))
    }

    fn capture_chunk_with_manifest(
        &self,
        layout: &ContentManifestObject,
        inode: InodeId,
        index: u64,
        other: Option<CapturedChunkPredecessor>,
        metadata: &PlacementReceipt,
        manifest: PatchManifestRead,
    ) -> Result<Option<CapturedChunkPredecessors>> {
        let len = content_chunk_len(layout.chunk_size, layout.file_size, index)?;
        let Some(reference) = find_chunk_in_manifest(layout, index).filter(|row| !row.is_hole() && row.len == len) else {
            return Ok(None);
        };
        let key = self.keyspace.scope(content_chunk_object_key_for_version(inode, reference.data_version, index));
        let Some(birth) = self.pool.raw_receipt_identity(DeviceIoClass::Data, key) else { return Ok(None); };
        let Some(read) = self.pool.prepare_member_reads_with_metadata(&[
            (key, reference.placement_receipt_generation, plain_content_frame_len(reference)),
        ], metadata)? else { return Ok(None); };
        Ok(Some(CapturedChunkPredecessors::LeasedOneWithManifest {
            reference: reference.clone(), birth, read, manifest, other,
        }))
    }

    fn capture_chunk_from_layout(
        &self,
        inode: InodeId,
        layout: &ContentManifestObject,
        index: u64,
        lease_only: bool,
    ) -> Result<Option<CapturedChunkPredecessor>> {
        let grain = layout.chunk_size;
        let chunk_len = content_chunk_len(grain, layout.file_size, index)? as usize;
        let Some(reference) = find_chunk_in_manifest(layout, index).filter(|row| !row.is_hole()) else {
            return Ok(self.pool.has_single_raw_checkpoint_inventory()
                .then_some(CapturedChunkPredecessor::Hole { index, len: chunk_len }));
        };
        if reference.len as usize != chunk_len {
            return Ok(None);
        }
        let key = content_chunk_object_key_for_version(inode, reference.data_version, index);
        let scoped_key = self.keyspace.scope(key);
        let Some(birth) = self.pool.raw_receipt_identity(DeviceIoClass::Data, scoped_key) else {
            return Ok(None);
        };
        if let Some(read) = self.pool.prepare_member_reads(&[(
            scoped_key, reference.placement_receipt_generation, plain_content_frame_len(reference),
        )])? {
            return Ok(Some(CapturedChunkPredecessor::Materialized {
                reference: reference.clone(), birth: RawProtectionIdentity::Singleton(birth), payload: PredecessorChunkPayload::Leased(read),
            }));
        }
        if lease_only {
            return Ok(None);
        }
        let Some((bytes, receipt)) = self.read_current_object(key)? else {
            return Ok(None);
        };
        if receipt.generation != reference.placement_receipt_generation || is_dedup_redirect(&bytes) {
            return Ok(None);
        }
        // Bound what can leave the owner, even for an invalid frame. The
        // encoder never stores more than one grain plus its framing.
        if bytes.len() > 2 * grain as usize {
            return Ok(None);
        }
        Ok(Some(CapturedChunkPredecessor::Materialized {
            reference: reference.clone(), birth: RawProtectionIdentity::Singleton(birth), payload: PredecessorChunkPayload::Owned(bytes),
        }))
    }

    pub(crate) fn read_all(&self, inode_id: InodeId, record: &InodeRecord) -> Result<Vec<u8>> {
        let layout = self.read_layout(inode_id, record)?;
        self.read_all_from_layout(layout, record.size)
    }

    pub(crate) fn read_all_from_layout(&self, layout: ContentLayout, size: u64) -> Result<Vec<u8>> {
        match layout {
            ContentLayout::Inline(content) => Ok(content.bytes),
            ContentLayout::Chunked(manifest) => {
                read_chunked_content_with(&manifest, size, |inode_id, chunk_ref| {
                    self.read_chunk(inode_id, chunk_ref)
                })
            }
        }
    }

    pub(crate) fn read_range(
        &self,
        layout: &ContentLayout,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>> {
        read_content_range_with(layout, offset, len, |inode_id, chunk_ref| {
            self.read_chunk(inode_id, chunk_ref)
        })
    }

    pub(super) fn small_map_birth(
        &self, inode: InodeId, row: &ContentChunkRef, one_read: bool,
    ) -> Result<crate::records::SmallMapBirth> {
        let key = self.keyspace.content_chunk(inode, row.data_version, row.chunk_index);
        let receipt = if one_read {
            let (bytes, receipt, checksum) = self.read_checked_chunk_frame(inode, row)?;
            self.verify_mapping_chunk_frame(inode, row, &bytes, checksum)?;
            receipt
        } else {
            let (_, receipt, _) = self.pool.get_with_current_receipt_and_stored_checksum(DeviceIoClass::Data, key)?
                .ok_or(FileSystemError::CorruptState { reason: "small mapping missing existing chunk" })?;
            self.read_chunk(inode, row)?;
            receipt
        };
        let (member, topology, payload_sequence, receipt_sequence) = self.pool.raw_receipt_identity(DeviceIoClass::Data, key)
            .ok_or(FileSystemError::CorruptState { reason: "small mapping missing current raw pair" })?.stable_coordinates();
        Ok(crate::records::SmallMapBirth {
            pool: self.pool.pool_guid(), member, topology, payload_sequence, receipt_sequence, digest: receipt.payload_digest,
        })
    }

    pub(crate) fn read_chunk(
        &self,
        inode_id: InodeId,
        chunk_ref: &ContentChunkRef,
    ) -> Result<ContentChunkObject> {
        self.read_chunk_with_redirect(inode_id, chunk_ref)
            .map(|(chunk, _)| chunk)
    }

    pub(crate) fn verify_recovered_chunks(
        &self,
        manifest: &ContentManifestObject,
        workers: &ContentVerificationWorkers,
    ) -> Result<()> {
        let check = |chunk: &ContentChunkRef| {
            if !chunk.is_hole() {
                self.read_chunk(manifest.inode_id, chunk)?;
            }
            Ok(())
        };
        if manifest.file_size < 8 * 1024 * 1024 || manifest.chunks.iter().any(|row| row.small_map_birth.is_some()) {
            return manifest.chunks.iter().try_for_each(check);
        }
        let Some((workers, _permit)) = workers.admit() else {
            return manifest.chunks.iter().try_for_each(check);
        };
        // At most eight selected records and 2 MiB of pinned raw bytes.
        // Take unsupported or failed windows through the exact original path
        // to retain its history/repair rules and first error in manifest order.
        let wave_len = (1024 * 1024 / manifest.chunk_size as usize).clamp(1, 8);
        for wave in manifest.chunks.chunks(wave_len) {
            if !self.try_verify_recovered_window(manifest.inode_id, wave, workers) {
                wave.iter().try_for_each(check)?;
            }
        }
        Ok(())
    }

    fn try_verify_recovered_window(
        &self,
        inode: InodeId,
        wave: &[ContentChunkRef],
        workers: &rayon::ThreadPool,
    ) -> bool {
        let chunks: Vec<_> = wave.iter().filter(|chunk| !chunk.is_hole()).collect();
        if chunks.len() < 2 {
            return false;
        }
        let keys: Vec<_> = chunks
            .iter()
            .map(|chunk| {
                let key = self
                    .keyspace
                    .content_chunk(inode, chunk.data_version, chunk.chunk_index);
                let plain_len = CONTENT_CHUNK_MAGIC.len() as u64 + 36 + u64::from(chunk.len);
                (key, chunk.placement_receipt_generation, plain_len)
            })
            .collect();
        let Ok(Some(plan)) = self.pool.prepare_member_reads(&keys) else {
            return false;
        };
        plan.read_map(Some(workers), |i, bytes, _receipt| {
            // Some policy layouts need a second current Pool read. Worker
            // threads never enter Pool ownership: redirects fall back.
            try_validate_chunk_bytes_with_get(inode, chunks[i], &bytes, |_| Ok(None))
                .is_ok_and(|chunk| chunk.is_some())
        })
        .is_some_and(|rows| rows.into_iter().all(|row| matches!(row, Ok(true))))
    }

    fn read_chunk_with_redirect(
        &self,
        inode_id: InodeId,
        chunk_ref: &ContentChunkRef,
    ) -> Result<(ContentChunkObject, bool)> {
        if chunk_ref.is_hole() {
            return Ok((
                ContentChunkObject {
                    inode_id,
                    data_version: 0,
                    chunk_index: chunk_ref.chunk_index,
                    bytes: vec![0_u8; chunk_ref.len as usize],
                },
                false,
            ));
        }

        let (bytes, checksum) = self.read_stored_chunk_with_checksum(inode_id, chunk_ref)?;
        self.decode_checked_chunk_frame(inode_id, chunk_ref, &bytes, checksum)
    }

    fn decode_checked_chunk_frame(
        &self, inode_id: InodeId, chunk_ref: &ContentChunkRef, bytes: &[u8], checksum: Option<IntegrityDigest64>,
    ) -> Result<(ContentChunkObject, bool)> {
        if checksum.unwrap_or_else(|| checksum64(bytes)) != chunk_ref.checksum {
            return Err(FileSystemError::CorruptState {
                reason: "Pool-authorized content chunk checksum or decode mismatch",
            });
        }
        try_decode_checked_chunk(inode_id, chunk_ref, bytes, |canonical_key| {
            Ok(self
                .read_current_object(canonical_key)?
                .map(|(canonical, _receipt)| canonical))
        })?
        .ok_or(FileSystemError::CorruptState {
            reason: "Pool-authorized content chunk checksum or decode mismatch",
        })
    }

    /// Recheck a retained row without keeping its decoded bytes.
    pub(super) fn verify_mapping_chunk(&self, inode: InodeId, row: &ContentChunkRef) -> Result<()> {
        let (bytes, checksum) = self.read_stored_chunk_with_checksum(inode, row)?;
        self.verify_mapping_chunk_frame(inode, row, &bytes, checksum)
    }

    fn verify_mapping_chunk_frame(
        &self, inode: InodeId, row: &ContentChunkRef, bytes: &[u8], checksum: Option<IntegrityDigest64>,
    ) -> Result<()> {
        if borrowed_mapping_frames() {
            let sum = checksum.unwrap_or_else(|| checksum64(bytes));
            if decode_plain_member_chunk(inode, row, bytes, sum).is_some() {
                return Ok(());
            }
            return self.decode_checked_chunk_frame(inode, row, bytes, Some(sum)).map(|_| ());
        }
        self.decode_checked_chunk_frame(inode, row, bytes, checksum).map(|_| ())
    }

    /// Stored frame at the generation named by a non-hole destination reference.
    #[cfg(feature = "replication-io")]
    pub(crate) fn read_stored_chunk(
        &self,
        inode_id: InodeId,
        chunk_ref: &ContentChunkRef,
    ) -> Result<Vec<u8>> {
        self.read_stored_chunk_with_checksum(inode_id, chunk_ref).map(|(bytes, _)| bytes)
    }

    fn read_stored_chunk_with_checksum(
        &self,
        inode_id: InodeId,
        chunk_ref: &ContentChunkRef,
    ) -> Result<(Vec<u8>, Option<IntegrityDigest64>)> {
        self.read_checked_chunk_frame(inode_id, chunk_ref).map(|(bytes, _, checksum)| (bytes, checksum))
    }

    fn read_checked_chunk_frame(
        &self, inode_id: InodeId, chunk_ref: &ContentChunkRef,
    ) -> Result<(Vec<u8>, PlacementReceipt, Option<IntegrityDigest64>)> {
        let key = content_chunk_object_key_for_version(
            inode_id,
            chunk_ref.data_version,
            chunk_ref.chunk_index,
        );
        let expected_generation = chunk_ref.placement_receipt_generation;
        if expected_generation == 0 {
            return Err(FileSystemError::ReceiptAuthorityMissing {
                object_key: key,
                expected_generation,
            });
        }
        let (bytes, receipt, checksum) = self.pool.get_with_current_receipt_and_stored_checksum(
                DeviceIoClass::Data, self.keyspace.scope(key),
            )?
                .ok_or(FileSystemError::ReceiptAuthorityUnavailable {
                    object_key: key,
                    expected_generation,
                })?;
        if let Some(birth) = chunk_ref.small_map_birth {
            let coordinates = self.pool.raw_receipt_identity(DeviceIoClass::Data, self.keyspace.scope(key))
                .map(|pair| pair.stable_coordinates());
            if self.pool.pool_guid() != birth.pool || receipt.generation != expected_generation
                || receipt.payload_digest != birth.digest
                || coordinates != Some((birth.member, birth.topology, birth.payload_sequence, birth.receipt_sequence))
            {
                return Err(FileSystemError::CorruptState { reason: "small mapping birth changed" });
            }
        }
        if receipt.generation != expected_generation
            && !self
                .pool
                .missing_rebuild_preserves_read_generation(&receipt, expected_generation)?
        {
            return Err(FileSystemError::ReceiptAuthorityStale {
                object_key: key,
                expected_generation,
                observed_generation: receipt.generation,
            });
        }

        Ok((bytes, receipt, checksum))
    }
}

fn plain_content_frame_len(chunk: &ContentChunkRef) -> u64 {
    CONTENT_CHUNK_MAGIC.len() as u64 + 2 * 2 + 4 * 8 + u64::from(chunk.len)
}

#[cfg(target_os = "linux")]
use tidefs_local_object_store::{pool::{DetachedMemberRead, PostedDetachedObject, PostedHostPage}, HostPageLearning, HostReadClient};

#[cfg(target_os = "linux")]
enum HostFileReadStage {
    Object(PostedDetachedObject),
    Page(PostedHostPage),
}

/// One aligned FUSE page and its exact, physically pinned input.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub struct PostedOpenRead {
    reader: DetachedMemberRead,
    view: std::sync::Arc<super::OpenFileRead>,
    keyspace: FilesystemObjectKeyspace,
    offset: u64,
    pending: HostFileReadStage,
    chunk: Option<(ContentChunkRef, u32)>,
    retain: Option<std::sync::Arc<std::sync::Mutex<super::DirectManifestCacheReport>>>,
}

#[cfg(target_os = "linux")]
impl PostedOpenRead {
    pub(crate) fn accepts_buffered_manifest(file: FileContentIdentity, bytes: &[u8]) -> bool {
        let Ok(ContentLayout::Chunked(manifest)) = decode_content_layout(bytes) else { return false; };
        (4096..=128 * 1024).contains(&manifest.chunk_size)
            && manifest.chunk_size.is_power_of_two()
            && file.size.div_ceil(u64::from(manifest.chunk_size)) == manifest.chunks.len() as u64
            && manifest.chunks.iter().all(|row| !row.is_hole() && row.placement_receipt_generation != 0 && row.small_map_birth.is_none())
            && validate_manifest(file, &manifest).is_ok()
    }

    pub(crate) fn post(client: &HostReadClient, reader: DetachedMemberRead,
        view: std::sync::Arc<super::OpenFileRead>, keyspace: FilesystemObjectKeyspace, offset: u64,
        buffered: bool, stats: Option<&std::sync::Arc<std::sync::Mutex<super::DirectManifestCacheReport>>>,
    ) -> Result<Option<Self>> {
        if offset % 4096 != 0 || offset.checked_add(4096).is_none_or(|end| end > view.file.size) {
            return Ok(None);
        }
        let key = keyspace.scope(content_object_key_for_version(view.file.inode, view.file.data_version));
        let retain = stats.cloned();
        let chunk = if let Some(stats) = &retain {
            match view.cached_manifest(&reader, key, stats, |bytes| Self::chunk_at(view.file, bytes, offset)) {
                Some(Err(FileSystemError::Unsupported { .. })) if buffered => return Ok(None),
                Some(result) => Some(result?),
                None => None,
            }
        } else { None };
        // Unsupported or evicted buffered layouts take the ordinary path
        // before any async stage has taken ownership of the kernel reply.
        if buffered && chunk.is_none() { return Ok(None); }
        let (target, expected) = match &chunk {
            Some((chunk, _)) => Self::chunk_target(keyspace, view.file, chunk),
            None => (key, None),
        };
        let Some(pending) = Self::post_chunk_or_object(client, &reader, &view, target, expected, offset, &chunk)?
        else { return Ok(None); };
        Ok(Some(Self { reader, view, keyspace, offset, pending, chunk, retain }))
    }

    fn post_chunk_or_object(client: &HostReadClient, reader: &DetachedMemberRead, view: &super::OpenFileRead,
        target: ObjectKey, expected: Option<(u64, u64)>, offset: u64, chunk: &Option<(ContentChunkRef, u32)>,
    ) -> Result<Option<HostFileReadStage>> {
        if let Some(binding) = expected.filter(|_| (client.page_learning() != HostPageLearning::Off)) {
            if let Some((_, grain)) = chunk.as_ref().filter(|(row, grain)| row.len == 128 * 1024 && *grain == row.len) {
                let ordinal = (offset % u64::from(*grain) / 4096) as usize;
                if let Some(posted) = view.post_cached_host_page(client, reader, target, ordinal, binding)? {
                    return Ok(Some(HostFileReadStage::Page(posted)));
                }
            }
        }
        Ok(reader.post_host_object(client, target, expected)?.map(HostFileReadStage::Object))
    }

    pub fn completion(&self) -> (std::os::fd::BorrowedFd<'_>, std::time::Instant) {
        match &self.pending {
            HostFileReadStage::Object(read) => read.completion(),
            HostFileReadStage::Page(read) => read.completion(),
        }
    }

    /// Keep the pinned view while discarding an abandoned request's result.
    pub fn drain(&mut self) -> std::io::Result<bool> {
        match &mut self.pending {
            HostFileReadStage::Object(read) => read.drain(),
            HostFileReadStage::Page(read) => read.drain(),
        }
    }

    pub fn terminal(&self) -> bool {
        match &self.pending {
            HostFileReadStage::Object(read) => read.terminal(),
            HostFileReadStage::Page(read) => read.terminal(),
        }
    }

    /// Advance at most one stage, with no fallback reads or Pool lock.
    pub fn collect(&mut self, client: &HostReadClient) -> Result<Option<Vec<u8>>> {
        let pending = match &mut self.pending {
            HostFileReadStage::Page(read) => {
                let result = self.reader.collect_verified_host_page(read)?;
                if result.is_some() && client.page_learning() == HostPageLearning::Reuse {
                    self.view.clear_host_page_probation();
                }
                return Ok(result);
            }
            HostFileReadStage::Object(read) => read,
        };
        let stamp_metadata = self.chunk.is_none() && self.retain.is_some();
        let stamp_pages = (client.page_learning() != HostPageLearning::Off) && self.chunk.as_ref()
            .is_some_and(|(row, grain)| row.len == 128 * 1024 && *grain == row.len);
        let Some(object) = self.reader.collect_host_object(pending, stamp_metadata, stamp_pages)?
        else { return Ok(None); };
        let file = self.view.file;
        if let Some((chunk, grain)) = &self.chunk {
            let payload = decode_plain_member_chunk(file.inode, chunk, object.bytes(), object.checksum())
                .ok_or(FileSystemError::CorruptState { reason: "host READ payload differs from its manifest" })?;
            let start = (self.offset % u64::from(*grain)) as usize;
            let page = payload.get(start..start + 4096).ok_or(FileSystemError::CorruptState {
                reason: "host READ payload does not contain the requested page",
            })?.to_vec();
            if stamp_pages {
                let payload_start = (plain_content_frame_len(chunk) - u64::from(chunk.len)) as usize;
                self.view.consider_host_pages(object, payload_start, client.page_learning());
            } else if client.page_learning() == HostPageLearning::Reuse {
                self.view.clear_host_page_probation();
            }
            return Ok(Some(page));
        }
        let chunk = Self::chunk_at(file, object.bytes(), self.offset)?;
        let (key, expected) = Self::chunk_target(self.keyspace, file, &chunk.0);
        let chunk = Some(chunk);
        let pending = Self::post_chunk_or_object(client, &self.reader, &self.view, key, expected, self.offset, &chunk)?
            .ok_or_else(Self::unavailable)?;
        if let Some(stats) = &self.retain {
            let (bytes, stamp) = object.into_metadata();
            self.view.retain_manifest(bytes, stamp, stats);
        }
        self.pending = pending;
        self.chunk = chunk;
        Ok(None)
    }

    fn unavailable() -> FileSystemError {
        FileSystemError::Unsupported { operation: "host READ", reason: "not one plain, pinned page" }
    }

    fn chunk_at(file: FileContentIdentity, bytes: &[u8], offset: u64) -> Result<(ContentChunkRef, u32)> {
        let manifest = decode_detached_manifest_window(file, bytes, offset, 4096)?.ok_or_else(Self::unavailable)?;
        let [chunk] = manifest.chunks.as_slice() else { return Err(Self::unavailable()); };
        if chunk.is_hole() || !(4096..=128 * 1024).contains(&manifest.chunk_size) {
            return Err(Self::unavailable());
        }
        Ok((chunk.clone(), manifest.chunk_size))
    }

    fn chunk_target(keyspace: FilesystemObjectKeyspace, file: FileContentIdentity,
        chunk: &ContentChunkRef,
    ) -> (ObjectKey, Option<(u64, u64)>) {
        (keyspace.scope(content_chunk_object_key_for_version(file.inode, chunk.data_version, chunk.chunk_index)),
         Some((chunk.placement_receipt_generation, plain_content_frame_len(chunk))))
    }
}

pub(crate) struct MemberReadPlan {
    manifest: ContentManifestObject,
    read: Option<tidefs_local_object_store::pool::PreparedMemberReads>,
    offset: u64,
    len: usize,
}

impl MemberReadPlan {
    pub(crate) const MIN_DETACHED_BYTES: usize = 128 * 1024;
    pub(crate) const MIN_FIXED_PAGE_REPLY: usize = 2048;

    pub(crate) fn fixed_buffered_page(offset: u64, len: usize, buffered: bool) -> bool {
        buffered && len == 4096 && offset % 4096 == 0
    }

    pub(crate) fn detached_request_size(len: usize) -> bool {
        len == Self::MIN_DETACHED_BYTES || (256 * 1024..=1024 * 1024).contains(&len)
    }

    pub(crate) fn prepare(
        reader: &MountedContentReadAuthority<'_>,
        layout: &ContentLayout,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        len: usize,
    ) -> Result<Option<Self>> {
        let len = record.size.saturating_sub(offset).min(len as u64) as usize;
        if !(256 * 1024..=1024 * 1024).contains(&len) {
            return Ok(None);
        }
        Self::prepare_layout(
            layout,
            reader.keyspace,
            inode_id,
            offset,
            len,
            |keys| reader.pool.prepare_member_reads(keys),
        )
    }

    pub(crate) fn prepare_detached(
        reader: tidefs_local_object_store::pool::DetachedMemberRead,
        keyspace: FilesystemObjectKeyspace,
        file: FileContentIdentity,
        offset: u64,
        len: usize,
    ) -> Result<Option<Self>> {
        Self::prepare_detached_with(reader, keyspace, file, offset, len, false, false, |reader, key, clipped| {
            let Some(bytes) = reader.read_metadata(key)? else { return Ok(None); };
            decode_detached_manifest_window(file, &bytes, offset, clipped)
        })
    }

    pub(super) fn prepare_for_open(
        reader: tidefs_local_object_store::pool::DetachedMemberRead,
        keyspace: FilesystemObjectKeyspace,
        view: &super::OpenFileRead,
        retained_stats: Option<&std::sync::Arc<std::sync::Mutex<super::DirectManifestCacheReport>>>,
        offset: u64,
        len: usize,
        buffered: bool,
        repeated_page_fill: bool,
    ) -> Result<Option<Self>> {
        let small_page = Self::fixed_buffered_page(offset, len, buffered);
        let plan = Self::prepare_detached_with(reader, keyspace, view.file, offset, len, true, small_page, |reader, key, clipped| {
            let decode = |bytes: &[u8]| decode_detached_manifest_window(view.file, bytes, offset, clipped);
            if let Some(stats) = retained_stats {
                view.with_pinned_manifest(reader, key, stats, decode)
            } else {
                let Some(bytes) = reader.read_metadata(key)? else { return Ok(None); };
                decode(&bytes)
            }
        })?;
        Ok(plan.map(|mut plan| {
            if repeated_page_fill && small_page && plan.len == len && plan.read.is_some() {
                // The validated chunk grain is a power of two and at least one
                // page. This only copies more bytes from the same leased row.
                let grain = u64::from(plan.manifest.chunk_size);
                let within_frame = grain - offset % grain;
                let available = (view.file.size - offset).min(within_frame).min((8 * len) as u64);
                plan.len = (available as usize / len) * len;
            }
            plan
        }))
    }

    fn prepare_detached_with(
        reader: tidefs_local_object_store::pool::DetachedMemberRead,
        keyspace: FilesystemObjectKeyspace,
        file: FileContentIdentity,
        offset: u64,
        len: usize,
        pinned: bool,
        small_page: bool,
        load: impl FnOnce(&tidefs_local_object_store::pool::DetachedMemberRead, ObjectKey, usize)
            -> Result<Option<ContentManifestObject>>,
    ) -> Result<Option<Self>> {
        let clipped = file.size.saturating_sub(offset).min(len as u64) as usize;
        let short = len == Self::MIN_DETACHED_BYTES;
        // A shorter reply can still require two full payload reads. Keep
        // at least half the request useful on the short path.
        let min_reply = if small_page {
            Self::MIN_FIXED_PAGE_REPLY
        } else if short {
            Self::MIN_DETACHED_BYTES / 2
        } else {
            256 * 1024
        };
        if clipped < min_reply || !(small_page || Self::detached_request_size(len)) {
            return Ok(None);
        }
        let key = keyspace.scope(content_object_key_for_version(file.inode, file.data_version));
        let Some(manifest) = load(&reader, key, clipped)? else {
            return Ok(None);
        };
        // A short request reads at most two payload rows, regardless of alignment.
        if (short && manifest.chunk_size as usize != len)
            || (small_page && !(4096..=Self::MIN_DETACHED_BYTES as u32).contains(&manifest.chunk_size))
        {
            return Ok(None);
        }
        Self::prepare_window(manifest, keyspace, file.inode, offset, clipped, |keys| {
            if pinned { reader.prepare_pinned(keys) } else { reader.prepare(keys) }
        })
    }

    fn prepare_layout(
        layout: &ContentLayout,
        keyspace: FilesystemObjectKeyspace,
        inode_id: InodeId,
        offset: u64,
        len: usize,
        prepare: impl FnOnce(&[(ObjectKey, u64, u64)]) -> tidefs_local_object_store::Result<Option<tidefs_local_object_store::pool::PreparedMemberReads>>,
    ) -> Result<Option<Self>> {
        let ContentLayout::Chunked(manifest) = layout else {
            return Ok(None);
        };
        let size = u64::from(manifest.chunk_size);
        let first = offset / size;
        let last = (offset + len as u64 - 1) / size;
        if last - first >= 8 {
            return Ok(None);
        }
        let range = manifest.chunks.partition_point(|c| c.chunk_index < first)
            ..manifest.chunks.partition_point(|c| c.chunk_index <= last);
        let manifest = ContentManifestObject { chunks: manifest.chunks[range].to_vec(), ..*manifest };
        Self::prepare_window(manifest, keyspace, inode_id, offset, len, prepare)
    }

    fn prepare_window(
        manifest: ContentManifestObject,
        keyspace: FilesystemObjectKeyspace,
        inode_id: InodeId,
        offset: u64,
        len: usize,
        prepare: impl FnOnce(&[(ObjectKey, u64, u64)]) -> tidefs_local_object_store::Result<Option<tidefs_local_object_store::pool::PreparedMemberReads>>,
    ) -> Result<Option<Self>> {
        if manifest.chunks.iter().map(|chunk| u64::from(chunk.len)).sum::<u64>() > 2 * 1024 * 1024 {
            return Ok(None);
        }
        let keys: Vec<_> = manifest.chunks
            .iter()
            .filter(|chunk| !chunk.is_hole())
            .map(|chunk| {
                let key = content_chunk_object_key_for_version(
                    inode_id,
                    chunk.data_version,
                    chunk.chunk_index,
                );
                (keyspace.scope(key), chunk.placement_receipt_generation, plain_content_frame_len(chunk))
            })
            .collect();
        // The entire manifest was validated before projecting this window.
        // With no materialized rows, there is nothing left to pin or read.
        let read = if keys.is_empty() {
            None
        } else {
            let Some(read) = prepare(&keys)? else { return Ok(None); };
            Some(read)
        };
        Ok(Some(Self { manifest, read, offset, len }))
    }

    pub(crate) fn has_parallel_payloads(&self) -> bool {
        self.manifest.chunks.iter().filter(|row| !row.is_hole()).nth(1).is_some()
    }

    pub(crate) fn read(self, workers: Option<&rayon::ThreadPool>) -> Result<Option<Vec<u8>>> {
        let Self { manifest, read, offset, len } = self;
        let Some(read) = read else { return Ok(Some(vec![0; len])); };
        let Some(output) = read.read_with_verified_checksums(workers) else {
            return Ok(None);
        };
        // Policy may have changed since the chunk was written. Redirects
        // and compressed chunks must use the existing read path.
        let algorithm = CONTENT_CHUNK_MAGIC.len() + 2;
        if output.iter().any(|result| {
            result.as_ref().is_ok_and(|(bytes, _)| {
                is_dedup_redirect(bytes)
                    || (bytes.starts_with(&CONTENT_CHUNK_MAGIC)
                        && bytes.get(algorithm..algorithm + 2).is_some_and(|tag| tag != [0, 0]))
            })
        }) {
            return Ok(None);
        }
        let mut output = output.into_iter();
        read_manifest_bytes_range(&manifest, offset, len, |inode_id, chunk_ref| {
            let (raw, checksum) = output.next().ok_or(FileSystemError::CorruptState {
                reason: "leased read is missing an exact chunk result",
            })??;
            let payload = decode_plain_member_chunk(inode_id, chunk_ref, &raw, checksum)
                .ok_or(FileSystemError::CorruptState {
                    reason: "Pool-authorized content chunk checksum or decode mismatch",
                })?;
            // The decoder consumes the entire frame; the payload is its suffix.
            let start = raw.len() - payload.len();
            Ok(MemberChunkBytes { raw, start })
        }).map(Some)
    }
}

pub(crate) fn read_content_layout_from_store(
    store: &LocalObjectStore,
    inode_id: InodeId,
    record: &InodeRecord,
) -> Result<ContentLayout> {
    read_content_layout_with_get(|key| Ok(store.get(key)?), inode_id, record)
}

#[cfg(feature = "distributed-repair")]
pub(crate) fn read_content_layout_from_store_in_keyspace(
    store: &LocalObjectStore,
    inode_id: InodeId,
    record: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
) -> Result<ContentLayout> {
    read_content_layout_with_get(|key| Ok(store.get(keyspace.scope(key))?), inode_id, record)
}

fn read_content_layout_from_write_store<S: ContentWriteStore + ?Sized>(
    store: &S,
    inode_id: InodeId,
    record: &InodeRecord,
) -> Result<ContentLayout> {
    read_content_layout_with_get(|key| store.get(key), inode_id, record)
}

fn read_content_layout_from_pool_in_keyspace(
    pool: &Pool,
    inode_id: InodeId,
    record: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
) -> Result<ContentLayout> {
    read_content_layout_with_get(
        |key| {
            Ok(pool
                .get_with_current_receipt(DeviceIoClass::Data, keyspace.scope(key))?
                .map(|(bytes, _receipt)| bytes))
        },
        inode_id,
        record,
    )
}

fn read_content_layout_with_get(
    mut get: impl FnMut(ObjectKey) -> Result<Option<Vec<u8>>>,
    inode_id: InodeId,
    record: &InodeRecord,
) -> Result<ContentLayout> {
    let bytes = get(content_object_key_for_version(inode_id, record.data_version))?;
    decode_content_layout_or_implicit_empty(inode_id, record, bytes)
}

fn decode_content_layout_or_implicit_empty(
    inode_id: InodeId,
    record: &InodeRecord,
    bytes: Option<Vec<u8>>,
) -> Result<ContentLayout> {
    let bytes = match bytes {
        Some(bytes) => bytes,
        None if record.size == 0 => {
            return Ok(empty_chunked_layout(inode_id, record.data_version));
        }
        None => {
            return Err(FileSystemError::CorruptState {
                reason: "file-like inode is missing its versioned content object",
            })
        }
    };
    decode_and_validate_content_layout(inode_id, record, &bytes)
}

fn decode_and_validate_content_layout(
    inode_id: InodeId,
    record: &InodeRecord,
    bytes: &[u8],
) -> Result<ContentLayout> {
    let layout = decode_content_layout(bytes)?;
    validate_content_layout(inode_id, record, &layout)?;
    Ok(layout)
}

pub(super) fn empty_chunked_layout(inode_id: InodeId, data_version: u64) -> ContentLayout {
    ContentLayout::Chunked(ContentManifestObject {
        inode_id,
        data_version,
        file_size: 0,
        chunk_size: content_chunk_size(),
        chunks: Vec::new(),
    })
}

pub(crate) fn decode_content_layout(bytes: &[u8]) -> Result<ContentLayout> {
    if bytes.starts_with(&CONTENT_MANIFEST_MAGIC)
        || bytes.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC)
    {
        decode_content_manifest(bytes).map(ContentLayout::Chunked)
    } else {
        decode_content(bytes).map(ContentLayout::Inline)
    }
}

impl ContentLayout {
    /// A sparse map with no named rows has no positions to reinterpret.
    /// Honor previously selected grains on every nonempty map.
    pub(crate) fn grant_write_grain(&self) -> u32 {
        match self {
            Self::Chunked(m) if m.chunks.is_empty() => m.chunk_size.min(16 * 1024),
            _ => self.write_chunk_size(),
        }
    }

    // Existing chunk indices name positions in this file, not in the current mount.
    pub(crate) fn write_chunk_size(&self) -> u32 {
        match self {
            Self::Chunked(manifest) => manifest.chunk_size,
            Self::Inline(_) => content_chunk_size(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileContentIdentity {
    pub(super) inode: InodeId,
    pub(super) data_version: u64,
    pub(super) size: u64,
}

impl From<&InodeRecord> for FileContentIdentity {
    fn from(record: &InodeRecord) -> Self {
        Self { inode: record.inode_id, data_version: record.data_version, size: record.size }
    }
}

pub(crate) fn validate_content_layout(
    inode_id: InodeId,
    record: &InodeRecord,
    layout: &ContentLayout,
) -> Result<()> {
    validate_layout_identity(FileContentIdentity { inode: inode_id, ..record.into() }, layout)
}

fn validate_layout_identity(file: FileContentIdentity, layout: &ContentLayout) -> Result<()> {
    match layout {
        ContentLayout::Inline(content) => {
            if content.inode_id != file.inode {
                return Err(FileSystemError::CorruptState {
                    reason: "content object belongs to a different inode",
                });
            }
            if content.data_version != file.data_version {
                return Err(FileSystemError::CorruptState {
                    reason: "content object data version does not match inode",
                });
            }
            if u64::try_from(content.bytes.len()).unwrap_or(u64::MAX) != file.size {
                return Err(FileSystemError::CorruptState {
                    reason: "content object size does not match inode",
                });
            }
        }
        ContentLayout::Chunked(manifest) => {
            validate_manifest(file, manifest)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_content_manifest(
    inode_id: InodeId,
    record: &InodeRecord,
    manifest: &ContentManifestObject,
) -> Result<()> {
    validate_manifest(FileContentIdentity { inode: inode_id, ..record.into() }, manifest)
}

fn validate_manifest(file: FileContentIdentity, manifest: &ContentManifestObject) -> Result<()> {
    let expected = validate_manifest_header(file, manifest, manifest.chunks.len())?;
    let mut previous = None;
    for chunk in &manifest.chunks {
        validate_manifest_row(manifest, expected, previous, chunk)?;
        previous = Some(chunk.chunk_index);
    }
    Ok(())
}

fn validate_manifest_header(
    file: FileContentIdentity,
    manifest: &ContentManifestObject,
    count: usize,
) -> Result<u64> {
    if manifest.inode_id != file.inode {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest belongs to a different inode",
        });
    }
    if manifest.data_version != file.data_version {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest data version does not match inode",
        });
    }
    if manifest.file_size != file.size {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest size does not match inode",
        });
    }

    if !is_valid_content_chunk_size(manifest.chunk_size) {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest chunk size is invalid (must be power of two, 512..1048576)",
        });
    }
    let expected_chunks = if file.size == 0 {
        0
    } else {
        (file.size - 1) / manifest.chunk_size as u64 + 1
    };
    if count as u64 > expected_chunks {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest has more chunks than file size allows",
        });
    }
    Ok(expected_chunks)
}

fn validate_manifest_row(
    manifest: &ContentManifestObject,
    expected_chunks: u64,
    prev_index: Option<u64>,
    chunk_ref: &ContentChunkRef,
) -> Result<()> {
    if prev_index.is_some_and(|pi| chunk_ref.chunk_index <= pi) {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest chunk indices are not strictly increasing",
        });
    }
    if chunk_ref.chunk_index >= expected_chunks {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest chunk index beyond file size",
        });
    }
    if chunk_ref.is_hole() {
        // Hole (sparse) chunk: data_version is the sentinel.
        // Validate structural fields; no object-store read needed.
        let hole_chunk_start = chunk_ref
            .chunk_index
            .checked_mul(manifest.chunk_size as u64)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let hole_remaining = manifest.file_size.saturating_sub(hole_chunk_start);
        let hole_expected_len = hole_remaining.min(manifest.chunk_size as u64) as u32;
        if chunk_ref.len != hole_expected_len {
            return Err(FileSystemError::CorruptState {
                reason: "content manifest hole chunk length does not match file size",
            });
        }
        if chunk_ref.checksum != IntegrityDigest64(0) {
            return Err(FileSystemError::CorruptState {
                reason: "content manifest hole chunk checksum is non-zero",
            });
        }
        return Ok(());
    }
    if chunk_ref.data_version > manifest.data_version {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest chunk data version is invalid",
        });
    }
    let chunk_start = chunk_ref
        .chunk_index
        .checked_mul(manifest.chunk_size as u64)
        .ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
    let remaining = manifest.file_size.saturating_sub(chunk_start);
    let expected_chunk_len = remaining.min(manifest.chunk_size as u64) as u32;
    if chunk_ref.len != expected_chunk_len {
        return Err(FileSystemError::CorruptState {
            reason: "content manifest chunk length does not match file size",
        });
    }
    Ok(())
}

fn decode_detached_manifest_window(
    file: FileContentIdentity,
    bytes: &[u8],
    offset: u64,
    len: usize,
) -> Result<Option<ContentManifestObject>> {
    if !(bytes.starts_with(&CONTENT_MANIFEST_MAGIC) || bytes.starts_with(&CONTENT_MANIFEST_SPARSE_MAGIC)) {
        validate_layout_identity(file, &decode_content_layout(bytes)?)?;
        return Ok(None);
    }
    let (mut decoder, mut manifest, count) = decode_manifest_header(bytes)?;
    let expected = validate_manifest_header(file, &manifest, count)?;
    let size = u64::from(manifest.chunk_size);
    let first = offset / size;
    let last = (offset + len as u64 - 1) / size;
    let bounded = last - first < 8;
    if bounded {
        manifest.chunks.reserve_exact((last - first + 1) as usize);
    }
    // Even outside the requested window, each row and the wire ending must verify.
    let mut previous = None;
    for _ in 0..count {
        let chunk = decode_manifest_row(&mut decoder)?;
        if chunk.small_map_birth.is_some() { return Ok(None); }
        validate_manifest_row(&manifest, expected, previous, &chunk)?;
        previous = Some(chunk.chunk_index);
        if bounded && (first..=last).contains(&chunk.chunk_index) {
            manifest.chunks.push(chunk);
        }
    }
    decoder.finish()?;
    Ok(bounded.then_some(manifest))
}

/// Validate raw chunk bytes: resolve dedup redirect, verify checksum,
/// decode, and check structural fields. Returns decoded chunk or `None` while
/// preserving storage-route read failures.
fn try_validate_chunk_bytes(
    store: &LocalObjectStore,
    pool: Option<&Pool>,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    raw_bytes: &[u8],
) -> Result<Option<(ContentChunkObject, bool)>> {
    try_validate_chunk_bytes_with_get(inode_id, chunk_ref, raw_bytes, |canonical_key| match pool {
        Some(pool) => Ok(pool.get(DeviceIoClass::Data, canonical_key)?),
        None => Ok(store.get(canonical_key)?),
    })
}

fn try_validate_chunk_bytes_from_write_store<S: ContentWriteStore + ?Sized>(
    store: &S,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    raw_bytes: &[u8],
) -> Result<Option<(ContentChunkObject, bool)>> {
    try_validate_chunk_bytes_with_get(inode_id, chunk_ref, raw_bytes, |canonical_key| {
        store.get(canonical_key)
    })
}

pub(crate) fn try_validate_chunk_bytes_with_get(
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    raw_bytes: &[u8],
    read_canonical: impl FnOnce(ObjectKey) -> Result<Option<Vec<u8>>>,
) -> Result<Option<(ContentChunkObject, bool)>> {
    // Checksum the raw stored bytes first. For dedup redirects this is
    // the redirect payload, not the resolved canonical data, matching
    // how checksum is computed in all write paths.
    if checksum64(raw_bytes) != chunk_ref.checksum {
        return Ok(None);
    }
    try_decode_checked_chunk(inode_id, chunk_ref, raw_bytes, read_canonical)
}

// Own the verified frame until its requested range has been copied.
struct MemberChunkBytes {
    raw: Vec<u8>,
    start: usize,
}

impl AsRef<[u8]> for MemberChunkBytes {
    fn as_ref(&self) -> &[u8] {
        &self.raw[self.start..]
    }
}

// `checksum` belongs to these exact bytes from the member batch.
fn decode_plain_member_chunk<'a>(
    inode_id: InodeId, chunk: &ContentChunkRef, raw: &'a [u8], checksum: IntegrityDigest64,
) -> Option<&'a [u8]> {
    if checksum != chunk.checksum {
        return None;
    }
    plain_mapping_payload(inode_id, chunk, raw)
}

pub(super) fn borrowed_mapping_frames() -> bool {
    std::env::var_os("TIDEFS_EXPERIMENT_MAPPING_BORROWED_FRAMES").as_deref() == Some(std::ffi::OsStr::new("1"))
}

// The caller binds the exact stored frame to its checksum and receipt.
pub(super) fn plain_mapping_payload<'a>(
    inode_id: InodeId, chunk: &ContentChunkRef, raw: &'a [u8],
) -> Option<&'a [u8]> {
    let frame = decode_content_chunk_frame(raw).ok()?;
    (frame.algorithm == ContentCompressionAlgorithm::None
        && frame.inode_id == inode_id
        && frame.data_version == chunk.data_version
        && frame.chunk_index == chunk.chunk_index
        && frame.payload.len() == chunk.len as usize)
        .then_some(frame.payload)
}

fn try_decode_checked_chunk(
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    raw_bytes: &[u8],
    read_canonical: impl FnOnce(ObjectKey) -> Result<Option<Vec<u8>>>,
) -> Result<Option<(ContentChunkObject, bool)>> {
    let resolved_vec;
    let mut resolved_canonical_key = None;
    let (chunk_bytes, resolved_via_dedup) = if is_dedup_redirect(raw_bytes) {
        let Ok(canonical_key) = decode_dedup_redirect(raw_bytes) else {
            return Ok(None);
        };
        let Some(canonical) = read_canonical(canonical_key)? else {
            return Ok(None);
        };
        resolved_canonical_key = Some(canonical_key);
        resolved_vec = canonical;
        (resolved_vec.as_slice(), true)
    } else {
        (raw_bytes, false)
    };
    let Ok(chunk) = crate::encoding::decode_content_chunk_exact(chunk_bytes, chunk_ref.len) else {
        return Ok(None);
    };
    if let Some(canonical_key) = resolved_canonical_key {
        let fingerprint = crate::encoding::compute_content_fingerprint(&chunk.bytes);
        if content_dedup_object_key(&fingerprint) != canonical_key {
            return Ok(None);
        }
    }
    // For dedup-resolved chunks, skip inode_id, data_version, and
    // chunk_index checks: the canonical data may have been written by
    // a different inode, with a different data version, and at a
    // different chunk offset (cross-file and intra-file dedup, #841).
    if !resolved_via_dedup
        && (chunk.inode_id != inode_id
            || chunk.data_version != chunk_ref.data_version
            || chunk.chunk_index != chunk_ref.chunk_index)
    {
        return Ok(None);
    }
    Ok(Some((chunk, resolved_via_dedup)))
}

/// Local historical-version fallback for a corrupt chunk.
///
/// The append-only object store preserves old copies of chunk keys in
/// segments not yet reclaimed by compaction.  When the current version
/// fails checksum, an older same-key copy may still satisfy the chunk
/// reference. This is a local recovery fallback, not a replica or media
/// redundancy claim.
fn try_self_heal_chunk(
    store: &LocalObjectStore,
    pool: Option<&Pool>,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    key: ObjectKey,
) -> Result<Option<ContentChunkObject>> {
    for location in store.version_locations_of(key).into_iter().rev() {
        let candidate = store.get_at_location(location)?;
        if let Some((chunk, _dedup)) =
            try_validate_chunk_bytes(store, pool, inode_id, chunk_ref, &candidate)?
        {
            return Ok(Some(chunk));
        }
    }
    Ok(None)
}

fn try_self_heal_chunk_from_write_store<S: ContentWriteStore + ?Sized>(
    store: &S,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    key: ObjectKey,
) -> Result<Option<ContentChunkObject>> {
    for location in store
        .raw_store()
        .version_locations_of(store.physical_key(key))
        .into_iter()
        .rev()
    {
        let candidate = store.raw_store().get_at_location(location)?;
        if let Some((chunk, _dedup)) =
            try_validate_chunk_bytes_from_write_store(store, inode_id, chunk_ref, &candidate)?
        {
            return Ok(Some(chunk));
        }
    }
    Ok(None)
}

fn read_content_chunk_from_write_store<S: ContentWriteStore + ?Sized>(
    store: &S,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
) -> Result<ContentChunkObject> {
    if chunk_ref.is_hole() {
        return Ok(ContentChunkObject {
            inode_id,
            data_version: 0,
            chunk_index: chunk_ref.chunk_index,
            bytes: vec![0_u8; chunk_ref.len as usize],
        });
    }

    let key = content_chunk_object_key_for_version(
        inode_id,
        chunk_ref.data_version,
        chunk_ref.chunk_index,
    );
    let (bytes, observed_receipt_generation) =
        store
            .get_with_receipt_generation(key)?
            .ok_or(FileSystemError::CorruptState {
                reason: "content manifest references a missing chunk object",
            })?;
    if let Some(observed_generation) = observed_receipt_generation {
        let expected_generation = chunk_ref.placement_receipt_generation;
        if expected_generation == 0 {
            return Err(FileSystemError::ReceiptAuthorityMissing {
                object_key: key,
                expected_generation,
            });
        }
        if observed_generation != expected_generation {
            return Err(FileSystemError::ReceiptAuthorityStale {
                object_key: key,
                expected_generation,
                observed_generation,
            });
        }
    }
    if let Some((chunk, _dedup)) =
        try_validate_chunk_bytes_from_write_store(store, inode_id, chunk_ref, &bytes)?
    {
        return Ok(chunk);
    }
    if observed_receipt_generation.is_none() {
        if let Some(chunk) = try_self_heal_chunk_from_write_store(store, inode_id, chunk_ref, key)?
        {
            return Ok(chunk);
        }
    }

    Err(FileSystemError::CorruptState {
        reason: "content chunk checksum mismatch (all historical versions also corrupt)",
    })
}

pub(crate) fn read_content_chunk_from_store(
    store: &LocalObjectStore,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    pool: Option<&Pool>,
) -> Result<ContentChunkObject> {
    // Hole (sparse) chunks have no backing object-store data; synthesize zeros.
    if chunk_ref.is_hole() {
        let bytes = vec![0_u8; chunk_ref.len as usize];
        return Ok(ContentChunkObject {
            inode_id,
            data_version: 0,
            chunk_index: chunk_ref.chunk_index,
            bytes,
        });
    }
    let key = content_chunk_object_key_for_version(
        inode_id,
        chunk_ref.data_version,
        chunk_ref.chunk_index,
    );

    let bytes = read_chunk_bytes_with_receipt(store, pool, chunk_ref, key)?;
    // Validate the chunk bytes. try_validate_chunk_bytes handles dedup
    // redirect resolution internally, including cross-file inode_id
    // validation skip for reflinked chunks (#841).
    if let Some((chunk, _dedup)) =
        try_validate_chunk_bytes(store, pool, inode_id, chunk_ref, &bytes)?
    {
        return Ok(chunk);
    }

    // Historical-version fallback: the current version failed integrity checks.
    // Because the object store is append-only, older copies of the same
    // chunk key may still exist in segments not yet reclaimed. This is a
    // local recovery fallback, not a replica or media redundancy guarantee.
    if let Some(chunk) = try_self_heal_chunk(store, pool, inode_id, chunk_ref, key)? {
        return Ok(chunk);
    }

    Err(FileSystemError::CorruptState {
        reason: "content chunk checksum mismatch (all historical versions also corrupt)",
    })
}

/// Read chunk bytes, preferring pool routing whenever a pool is available.
///
/// Receiptless chunks (generation == 0) use the pool's no-receipt read
/// behavior when possible. Reads where no pool is available fall back to the
/// raw store get.
fn read_chunk_bytes_with_receipt(
    store: &LocalObjectStore,
    pool: Option<&Pool>,
    chunk_ref: &ContentChunkRef,
    key: ObjectKey,
) -> Result<Vec<u8>> {
    let Some(pool) = pool else {
        return store.get(key)?.ok_or(FileSystemError::CorruptState {
            reason: "content manifest references a missing chunk object",
        });
    };

    let expected_gen = chunk_ref.placement_receipt_generation;

    if expected_gen == 0 {
        return match pool.get(DeviceIoClass::Data, key) {
            Ok(Some(bytes)) => Ok(bytes),
            Ok(None) => Err(FileSystemError::CorruptState {
                reason: "content manifest references a missing chunk object",
            }),
            Err(e) => Err(FileSystemError::Store(e)),
        };
    }

    // Query the pool receipt authority for this key.
    let receipt = match pool.placement_receipt_for_key(DeviceIoClass::Data, key) {
        Ok(Some(receipt)) => receipt,
        Ok(None) => {
            return Err(FileSystemError::ReceiptAuthorityMissing {
                object_key: key,
                expected_generation: expected_gen,
            });
        }
        Err(_) => {
            return Err(FileSystemError::ReceiptAuthorityUnavailable {
                object_key: key,
                expected_generation: expected_gen,
            });
        }
    };

    // Classify the receipt evidence against the chunk ref's recorded generation.
    match classify_read_receipt(&receipt, expected_gen) {
        ReadReceiptEvidence::Valid { .. } => {
            // Receipt is committed authority: route through pool for
            // receipt-verified device selection.
            match pool.get(DeviceIoClass::Data, key) {
                Ok(Some(bytes)) => Ok(bytes),
                Ok(None) => Err(FileSystemError::CorruptState {
                    reason: "content chunk receipt verified but pool read returned no data",
                }),
                Err(e) => Err(FileSystemError::Store(e)),
            }
        }
        ReadReceiptEvidence::Unavailable { .. } => {
            Err(FileSystemError::ReceiptAuthorityUnavailable {
                object_key: key,
                expected_generation: expected_gen,
            })
        }
        ReadReceiptEvidence::Missing { .. } => Err(FileSystemError::ReceiptAuthorityMissing {
            object_key: key,
            expected_generation: expected_gen,
        }),
        ReadReceiptEvidence::Stale {
            observed_generation,
            ..
        } => Err(FileSystemError::ReceiptAuthorityStale {
            object_key: key,
            expected_generation: expected_gen,
            observed_generation,
        }),
        ReadReceiptEvidence::Synthetic { .. } => Err(FileSystemError::ReceiptAuthoritySynthetic {
            object_key: key,
            expected_generation: expected_gen,
        }),
        ReadReceiptEvidence::MalformedPolicy { generation } => {
            Err(FileSystemError::ReceiptAuthorityMalformedPolicy {
                object_key: key,
                generation,
            })
        }
        ReadReceiptEvidence::UnderWidth {
            generation,
            target_count,
            required_width,
        } => Err(FileSystemError::ReceiptAuthorityUnderWidth {
            object_key: key,
            generation,
            target_count,
            required_width,
        }),
        ReadReceiptEvidence::OverWidth {
            generation,
            target_count,
            required_width,
        } => Err(FileSystemError::ReceiptAuthorityOverWidth {
            object_key: key,
            generation,
            target_count,
            required_width,
        }),
    }
}

#[cfg(feature = "data-policy")]
fn encode_new_canonical_chunk<S: ContentWriteStore>(
    store: &mut S,
    record: &InodeRecord,
    chunk_index: u64,
    chunk_bytes: &[u8],
    fingerprint: ContentFingerprint,
    canonical_key: ObjectKey,
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] quorum_store: &mut Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
    #[cfg(feature = "quorum-write")] replicate_to_quorum: bool,
) -> Result<Vec<u8>> {
    let encoded = encode_content_chunk(record, chunk_index, chunk_bytes, compression_policy)?;
    let _ = store.put_with_receipt(canonical_key, &encoded)?;
    #[cfg(feature = "quorum-write")]
    if replicate_to_quorum {
        if let Some(qs) = quorum_store.as_deref_mut() {
            let _ = qs.quorum_put(store.physical_key(canonical_key), &encoded);
        }
    }
    dedup_index.insert(fingerprint, canonical_key);
    let keyspace = store.keyspace();
    crate::dedup_refcount::DedupRefCount::init_in_keyspace(
        store.raw_store_mut(),
        &fingerprint,
        keyspace,
    )?;
    Ok(crate::encoding::encode_dedup_redirect(canonical_key))
}

fn validate_dedup_canonical_payload(
    canonical_key: ObjectKey,
    canonical_bytes: &[u8],
    expected_fingerprint: ContentFingerprint,
) -> Result<ContentChunkObject> {
    let chunk = decode_content_chunk(canonical_bytes)?;
    let observed_fingerprint = crate::encoding::compute_content_fingerprint(&chunk.bytes);
    if observed_fingerprint != expected_fingerprint
        || content_dedup_object_key(&observed_fingerprint) != canonical_key
    {
        return Err(FileSystemError::CorruptState {
            reason: "dedup canonical payload does not match its content-addressed key",
        });
    }
    Ok(chunk)
}

fn encode_chunk_with_dedup<S: ContentWriteStore>(
    dedup_enabled: bool,
    _store: &mut S,
    record: &InodeRecord,
    chunk_index: u64,
    chunk_bytes: &[u8],
    _dedup_index: &mut DedupIndex,
    #[cfg(all(feature = "quorum-write", feature = "data-policy"))] quorum_store: &mut Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    #[cfg(all(feature = "quorum-write", not(feature = "data-policy")))] _quorum_store: &mut Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
) -> Result<Vec<u8>> {
    if !dedup_enabled {
        return encode_content_chunk(record, chunk_index, chunk_bytes, compression_policy);
    }

    #[cfg(not(feature = "data-policy"))]
    return Err(FileSystemError::Unsupported {
        operation: "deduplicate mounted content",
        reason: "content deduplication requires the data-policy feature",
    });

    #[cfg(feature = "data-policy")]
    {
        let fingerprint = crate::encoding::compute_content_fingerprint(chunk_bytes);
        let hash = fingerprint.as_dedup_hash();
        let canonical_key = crate::object_keys::content_dedup_object_key(&fingerprint);
        let mut canonical_read_error = None;
        let decision = decide_inline_dedup(
            &hash,
            canonical_key,
            |candidate| _dedup_index.lookup_hash(candidate),
            |candidate| match _store.get(candidate) {
                Ok(Some(bytes)) => {
                    match validate_dedup_canonical_payload(candidate, &bytes, fingerprint) {
                        Ok(_) => true,
                        Err(err) => {
                            canonical_read_error = Some(err);
                            false
                        }
                    }
                }
                Ok(None) => false,
                Err(err) => {
                    canonical_read_error = Some(err);
                    false
                }
            },
        );
        if let Some(err) = canonical_read_error {
            return Err(err);
        }

        match decision {
            InlineDedupDecision::SessionHit { canonical } => {
                _dedup_index.record_dedup_hit(u64::from(content_chunk_size()));
                let keyspace = _store.keyspace();
                let _ = crate::dedup_refcount::DedupRefCount::increment_in_keyspace(
                    _store.raw_store_mut(),
                    &fingerprint,
                    keyspace,
                );
                Ok(crate::encoding::encode_dedup_redirect(canonical))
            }
            InlineDedupDecision::CanonicalStoreHit { canonical } => {
                _dedup_index.insert(fingerprint, canonical);
                _dedup_index.record_dedup_hit(u64::from(content_chunk_size()));
                let keyspace = _store.keyspace();
                let _ = crate::dedup_refcount::DedupRefCount::increment_in_keyspace(
                    _store.raw_store_mut(),
                    &fingerprint,
                    keyspace,
                );
                Ok(crate::encoding::encode_dedup_redirect(canonical))
            }
            InlineDedupDecision::StaleSessionEntry { .. } => {
                _dedup_index.remove(&fingerprint);
                encode_new_canonical_chunk(
                    _store,
                    record,
                    chunk_index,
                    chunk_bytes,
                    fingerprint,
                    canonical_key,
                    _dedup_index,
                    #[cfg(feature = "quorum-write")]
                    quorum_store,
                    compression_policy,
                    #[cfg(feature = "quorum-write")]
                    false,
                )
            }
            InlineDedupDecision::Miss { canonical } => encode_new_canonical_chunk(
                _store,
                record,
                chunk_index,
                chunk_bytes,
                fingerprint,
                canonical,
                _dedup_index,
                #[cfg(feature = "quorum-write")]
                quorum_store,
                compression_policy,
                #[cfg(feature = "quorum-write")]
                true,
            ),
        }
    }
}

pub(crate) fn write_chunked_content<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    record: &InodeRecord,
    bytes: &[u8],
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
) -> Result<()> {
    write_chunked_content_with_outcome(
        dedup_enabled,
        store,
        record,
        bytes,
        dedup_index,
        #[cfg(feature = "quorum-write")]
        quorum_store,
        compression_policy,
    )
    .map(|_| ())
}

/// Seal one short target and its manifest before the namespace can name it.
/// This stages content only; it does not select a new filesystem root.
pub(crate) fn write_short_symlink_content(
    store: &mut FilesystemContentWriteStore<PoolStoreMut<'_>>,
    record: &InodeRecord,
    target: &[u8],
    dedup_index: &mut DedupIndex,
    compression: &ContentCompressionPolicy,
) -> Result<()> {
    let grain = content_chunk_size();
    debug_assert!(!target.is_empty() && target.len() <= grain as usize);
    let encoded = encode_content_chunk(record, 0, target, compression)?;
    let leaf = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
    let parent = content_object_key_for_version(record.inode_id, record.data_version);
    store.put_prepublication_data_with_parent(&[(leaf, &encoded)], parent, |leaves| {
        let [leaf] = leaves else { unreachable!("one symlink target") };
        encode_content_manifest(&ContentManifestObject {
            inode_id: record.inode_id,
            data_version: record.data_version,
            file_size: record.size,
            chunk_size: grain,
            chunks: vec![ContentChunkRef {
                chunk_index: 0,
                data_version: record.data_version,
                len: target.len() as u32,
                checksum: leaf.checksum,
                placement_receipt_generation: leaf.generation,
                small_map_birth: None,
            }],
        })
    })?;
    dedup_index.record_chunk_written();
    Ok(())
}

pub(crate) fn write_chunked_content_with_outcome<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    record: &InodeRecord,
    bytes: &[u8],
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] mut quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
) -> Result<ContentWriteOutcome> {
    let actual_size = u64::try_from(bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
        requested: u64::MAX,
    })?;
    if actual_size != record.size {
        return Err(FileSystemError::CorruptState {
            reason: "content byte length does not match inode size",
        });
    }
    let mut chunks = Vec::new();
    for (position, chunk_bytes) in bytes.chunks(content_chunk_size() as usize).enumerate() {
        let chunk_index = position as u64;
        let per_inode_key =
            content_chunk_object_key_for_version(record.inode_id, record.data_version, chunk_index);
        let encoded = encode_chunk_with_dedup(
            dedup_enabled,
            store,
            record,
            chunk_index,
            chunk_bytes,
            dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            compression_policy,
        )?;
        dedup_index.record_chunk_written();
        let checksum = checksum64(&encoded);
        let chunk_receipt = store.put_with_receipt(per_inode_key, &encoded)?;
        #[cfg(feature = "quorum-write")]
        if let Some(ref mut qs) = quorum_store {
            let _ = qs.quorum_put(store.physical_key(per_inode_key), &encoded);
        }
        chunks.push(ContentChunkRef {
            chunk_index,
            data_version: record.data_version,
            len: chunk_bytes.len() as u32,
            checksum,
            placement_receipt_generation: chunk_receipt.generation,
            small_map_birth: None,
        });
    }
    let manifest = ContentManifestObject {
        inode_id: record.inode_id,
        data_version: record.data_version,
        file_size: record.size,
        chunk_size: content_chunk_size(),
        chunks,
    };
    let manifest_receipt = store.put_with_receipt(
        content_object_key_for_version(record.inode_id, record.data_version),
        &encode_content_manifest(&manifest),
    )?;
    Ok(ContentWriteOutcome::chunked(manifest, manifest_receipt))
}

fn write_same_size_sparse_overlay<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    old_layout: &ContentLayout,
    old_manifest: &ContentManifestObject,
    old_record: &InodeRecord,
    new_record: &InodeRecord,
    overlay_offset: u64,
    overlay_bytes: &[u8],
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] mut quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
) -> Result<ContentWriteOutcome> {
    let chunk_count = content_chunk_count(old_manifest.chunk_size, new_record.size)?;
    let mut chunks_by_index = BTreeMap::new();
    for old_ref in &old_manifest.chunks {
        if old_ref.chunk_index >= chunk_count {
            continue;
        }
        let new_len = content_chunk_len(old_manifest.chunk_size, new_record.size, old_ref.chunk_index)?;
        if old_ref.len != new_len {
            continue;
        }
        let chunk_start = content_chunk_start(old_manifest.chunk_size, old_ref.chunk_index)?;
        let chunk_end =
            chunk_start
                .checked_add(u64::from(new_len))
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
        if range_intersects_overlay(chunk_start, chunk_end, overlay_offset, overlay_bytes)? {
            continue;
        }
        chunks_by_index.insert(old_ref.chunk_index, old_ref.clone());
    }

    let Some((first_overlay_chunk, last_overlay_chunk)) =
        overlay_chunk_index_bounds(old_manifest.chunk_size, new_record.size, overlay_offset, overlay_bytes.len())?
    else {
        return Err(FileSystemError::CorruptState {
            reason: "nonempty same-size overlay does not intersect its new content",
        });
    };

    for chunk_index in first_overlay_chunk..=last_overlay_chunk {
        let chunk_len = content_chunk_len(old_manifest.chunk_size, new_record.size, chunk_index)? as usize;
        let old_chunk_is_sparse_zero = match find_chunk_in_manifest(old_manifest, chunk_index) {
            Some(chunk_ref) => chunk_ref.is_hole(),
            None => true,
        };
        if old_chunk_is_sparse_zero
            && overlay_chunk_writes_only_zeros(
                old_manifest.chunk_size,
                chunk_index,
                chunk_len as u32,
                overlay_offset,
                overlay_bytes,
            )?
        {
            continue;
        }

        let mut chunk_bytes = vec![0_u8; chunk_len];
        copy_old_content_into_chunk(
            store,
            old_layout,
            old_record.size,
            chunk_index,
            &mut chunk_bytes,
        )?;
        overlay_chunk_bytes(old_manifest.chunk_size, chunk_index, overlay_offset, overlay_bytes, &mut chunk_bytes)?;

        let per_inode_key = content_chunk_object_key_for_version(
            new_record.inode_id,
            new_record.data_version,
            chunk_index,
        );
        let encoded = encode_chunk_with_dedup(
            dedup_enabled,
            store,
            new_record,
            chunk_index,
            &chunk_bytes,
            dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            compression_policy,
        )?;
        dedup_index.record_chunk_written();
        let checksum = checksum64(&encoded);
        let chunk_receipt = store.put_with_receipt(per_inode_key, &encoded)?;
        #[cfg(feature = "quorum-write")]
        if let Some(ref mut qs) = quorum_store {
            let _ = qs.quorum_put(store.physical_key(per_inode_key), &encoded);
        }
        chunks_by_index.insert(
            chunk_index,
            ContentChunkRef {
                chunk_index,
                data_version: new_record.data_version,
                len: chunk_bytes.len() as u32,
                checksum,
                placement_receipt_generation: chunk_receipt.generation,
                small_map_birth: None,
            },
        );
    }

    let manifest = ContentManifestObject {
        inode_id: new_record.inode_id,
        data_version: new_record.data_version,
        file_size: new_record.size,
        chunk_size: old_manifest.chunk_size,
        chunks: chunks_by_index.into_values().collect(),
    };
    let manifest_key = content_object_key_for_version(new_record.inode_id, new_record.data_version);
    let manifest_encoded = encode_content_manifest_sparse(&manifest);
    let manifest_receipt = store.put_with_receipt(manifest_key, &manifest_encoded)?;
    #[cfg(feature = "quorum-write")]
    if let Some(ref mut qs) = quorum_store {
        let _ = qs.quorum_put(store.physical_key(manifest_key), &manifest_encoded);
    }
    Ok(ContentWriteOutcome::chunked(manifest, manifest_receipt))
}

fn write_sparse_patch_batch<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    old_layout: &ContentLayout,
    old_manifest: &ContentManifestObject,
    old_record: &InodeRecord,
    new_record: &InodeRecord,
    patches: &[ContentOverlayPatch<'_>],
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] mut quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
) -> Result<ContentWriteOutcome> {
    let chunk_count = content_chunk_count(old_manifest.chunk_size, new_record.size)?;
    let mut patches_by_chunk: BTreeMap<u64, Vec<ContentOverlayPatch<'_>>> = BTreeMap::new();
    for patch in patches {
        let Some((first_chunk, last_chunk)) =
            overlay_chunk_index_bounds(old_manifest.chunk_size, new_record.size, patch.offset, patch.bytes.len())?
        else {
            continue;
        };
        for chunk_index in first_chunk..=last_chunk {
            patches_by_chunk
                .entry(chunk_index)
                .or_default()
                .push(*patch);
        }
    }

    let mut chunks_by_index = BTreeMap::new();
    let mut chunk_batch = Vec::new();
    for old_ref in &old_manifest.chunks {
        if old_ref.chunk_index >= chunk_count {
            continue;
        }
        if old_ref.is_hole() && !patches_by_chunk.contains_key(&old_ref.chunk_index) {
            let new_len = content_chunk_len(old_manifest.chunk_size, new_record.size, old_ref.chunk_index)?;
            chunks_by_index.insert(
                old_ref.chunk_index,
                ContentChunkRef::hole(old_ref.chunk_index, new_len),
            );
            continue;
        }

        if patches_by_chunk.contains_key(&old_ref.chunk_index) {
            continue;
        }
        let new_len = content_chunk_len(old_manifest.chunk_size, new_record.size, old_ref.chunk_index)?;
        if old_ref.len == new_len {
            chunks_by_index.insert(old_ref.chunk_index, old_ref.clone());
            continue;
        }

        let mut chunk_bytes = vec![0_u8; new_len as usize];
        copy_old_content_into_chunk(
            store,
            old_layout,
            old_record.size,
            old_ref.chunk_index,
            &mut chunk_bytes,
        )?;
        let per_inode_key = content_chunk_object_key_for_version(
            new_record.inode_id,
            new_record.data_version,
            old_ref.chunk_index,
        );
        let encoded = encode_chunk_with_dedup(
            dedup_enabled,
            store,
            new_record,
            old_ref.chunk_index,
            &chunk_bytes,
            dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            compression_policy,
        )?;

        chunk_batch.push(PreparedChunk { key: per_inode_key, encoded, index: old_ref.chunk_index, len: chunk_bytes.len() as u32 });
    }

    for (chunk_index, chunk_patches) in patches_by_chunk {
        let chunk_len = content_chunk_len(old_manifest.chunk_size, new_record.size, chunk_index)? as usize;
        let old_chunk_is_sparse_zero = match find_chunk_in_manifest(old_manifest, chunk_index) {
            Some(chunk_ref) => chunk_ref.is_hole(),
            None => true,
        };
        let chunk_start = content_chunk_start(old_manifest.chunk_size, chunk_index)?;
        let replacement = chunk_patches.last().and_then(|patch| {
            let start = usize::try_from(chunk_start.checked_sub(patch.offset)?).ok()?;
            patch.bytes.get(start..start.checked_add(chunk_len)?)
        });
        let chunk_bytes = if let Some(replacement) = replacement {
            // In write order this patch is last and supplies every byte.
            // Earlier overlays and the authenticated old layout's payload
            // cannot contribute to this chunk. Do not fetch or copy them.
            std::borrow::Cow::Borrowed(replacement)
        } else {
            let mut chunk_bytes = vec![0_u8; chunk_len];
            copy_old_content_into_chunk(
                store,
                old_layout,
                old_record.size,
                chunk_index,
                &mut chunk_bytes,
            )?;
            for patch in chunk_patches {
                overlay_chunk_bytes(old_manifest.chunk_size, chunk_index, patch.offset, patch.bytes, &mut chunk_bytes)?;
            }
            std::borrow::Cow::Owned(chunk_bytes)
        };
        if old_chunk_is_sparse_zero && chunk_bytes.iter().all(|byte| *byte == 0) {
            continue;
        }

        let per_inode_key = content_chunk_object_key_for_version(
            new_record.inode_id,
            new_record.data_version,
            chunk_index,
        );
        let encoded = encode_chunk_with_dedup(
            dedup_enabled,
            store,
            new_record,
            chunk_index,
            &chunk_bytes,
            dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            compression_policy,
        )?;

        chunk_batch.push(PreparedChunk { key: per_inode_key, encoded, index: chunk_index, len: chunk_bytes.len() as u32 });
    }

    publish_sparse_patch_batch(
        old_manifest.chunk_size,
        dedup_index,
        store,
        new_record,
        chunks_by_index,
        chunk_batch,
        #[cfg(feature = "quorum-write")]
        quorum_store,
    )
}

fn write_inline_sparse_patch_batch<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    old_layout: &ContentLayout,
    old_record: &InodeRecord,
    new_record: &InodeRecord,
    patches: &[ContentOverlayPatch<'_>],
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] mut quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
) -> Result<ContentWriteOutcome> {
    let old_chunk_count = content_chunk_count(old_layout.write_chunk_size(), old_record.size)?;
    let new_chunk_count = content_chunk_count(old_layout.write_chunk_size(), new_record.size)?;
    let mut patches_by_chunk: BTreeMap<u64, Vec<ContentOverlayPatch<'_>>> = BTreeMap::new();
    for patch in patches {
        let Some((first_chunk, last_chunk)) =
            overlay_chunk_index_bounds(old_layout.write_chunk_size(), new_record.size, patch.offset, patch.bytes.len())?
        else {
            continue;
        };
        for chunk_index in first_chunk..=last_chunk {
            patches_by_chunk
                .entry(chunk_index)
                .or_default()
                .push(*patch);
        }
    }

    let mut chunk_batch = Vec::new();
    {
        let mut stage_chunk =
            |chunk_index: u64, chunk_patches: Vec<ContentOverlayPatch<'_>>| -> Result<()> {
                let chunk_len = content_chunk_len(old_layout.write_chunk_size(), new_record.size, chunk_index)? as usize;
                let mut chunk_bytes = vec![0_u8; chunk_len];
                copy_old_content_into_chunk(
                    store,
                    old_layout,
                    old_record.size,
                    chunk_index,
                    &mut chunk_bytes,
                )?;
                for patch in chunk_patches {
                    overlay_chunk_bytes(old_layout.write_chunk_size(), chunk_index, patch.offset, patch.bytes, &mut chunk_bytes)?;
                }
                if chunk_bytes.iter().all(|byte| *byte == 0) {
                    return Ok(());
                }

                let per_inode_key = content_chunk_object_key_for_version(
                    new_record.inode_id,
                    new_record.data_version,
                    chunk_index,
                );
                let encoded = encode_chunk_with_dedup(
                    dedup_enabled,
                    store,
                    new_record,
                    chunk_index,
                    &chunk_bytes,
                    dedup_index,
                    #[cfg(feature = "quorum-write")]
                    &mut quorum_store,
                    compression_policy,
                )?;

                chunk_batch.push(PreparedChunk { key: per_inode_key, encoded, index: chunk_index, len: chunk_bytes.len() as u32 });
                Ok(())
            };

        // Inline layouts already contain their full physical payload. Convert
        // that payload one content chunk at a time, then visit only patched
        // chunks in the sparse extension instead of allocating the new logical
        // file size.
        for chunk_index in 0..old_chunk_count.min(new_chunk_count) {
            stage_chunk(
                chunk_index,
                patches_by_chunk.remove(&chunk_index).unwrap_or_default(),
            )?;
        }
        for (chunk_index, chunk_patches) in patches_by_chunk {
            stage_chunk(chunk_index, chunk_patches)?;
        }
    }

    publish_sparse_patch_batch(
        old_layout.write_chunk_size(),
        dedup_index,
        store,
        new_record,
        BTreeMap::new(),
        chunk_batch,
        #[cfg(feature = "quorum-write")]
        quorum_store,
    )
}

// Owned by the imported Pool, not by each dataset. A caller already holds
// the shared owner, so at most one complete image per Pool enters this lane.
const WRITE_WORK_ITEMS: usize = 2 * tidefs_dataset_properties::MAX_WRITE_WORKERS as usize;

#[derive(Debug)]
pub(crate) struct WriteChunkWorkers {
    available: usize,
    budget: WorkerBudget,
    node_limit: usize,
    pool_limit: usize,
    executor: Option<rayon::ThreadPool>,
    threads: Vec<JoinHandle<()>>,
}

impl WriteChunkWorkers {
    pub(crate) fn with_budget(budget: WorkerBudget) -> Self {
        Self {
            budget,
            available: thread::available_parallelism().map_or(1, usize::from),
            node_limit: usize::from(tidefs_dataset_properties::MAX_WRITE_WORKERS),
            pool_limit: usize::from(tidefs_dataset_properties::DEFAULT_WRITE_WORKERS),
            executor: None,
            threads: Vec::new(),
        }
    }

    pub(crate) fn set_node_limit(&mut self, node_limit: Option<u8>) {
        let max = tidefs_dataset_properties::MAX_WRITE_WORKERS;
        self.node_limit = usize::from(node_limit.unwrap_or(max).min(max));
        self.enforce_limit();
    }

    pub(crate) fn set_pool_limit(&mut self, pool_limit: u64) {
        self.pool_limit =
            pool_limit.min(u64::from(tidefs_dataset_properties::MAX_WRITE_WORKERS)) as usize;
        self.enforce_limit();
    }

    fn ceiling(&self) -> usize {
        self.budget.limit(self.pool_limit.min(self.node_limit).min(self.available))
    }

    fn enforce_limit(&mut self) {
        if self.threads.len() > self.ceiling() {
            self.stop();
        }
    }

    fn stop(&mut self) {
        // Never start a replacement lane while the retired workers remain
        // alive. All work has joined before the owner can call this method.
        drop(self.executor.take());
        for worker in self.threads.drain(..) {
            let _ = worker.join();
        }
    }

    fn prepare<T>(
        &mut self,
        ready_chunks: usize,
        prepare: impl FnOnce(&rayon::ThreadPool) -> T,
    ) -> Option<T> {
        let target = (ready_chunks.min(WRITE_WORK_ITEMS) / 2).min(self.ceiling());
        if target < 2 {
            return None;
        }
        let _permit = self.budget.try_reserve(target.max(self.threads.len()))?;
        if self.threads.len() < target {
            self.stop();
            let executor = rayon::ThreadPoolBuilder::new()
                .num_threads(target)
                .spawn_handler(|worker| {
                    self.threads.push(
                        thread::Builder::new()
                            .name(format!("tidefs-write-{}", worker.index()))
                            .spawn(|| worker.run())?,
                    );
                    Ok(())
                })
                .build();
            match executor {
                Ok(executor) => self.executor = Some(executor),
                Err(_) => self.stop(),
            }
        }
        self.executor.as_ref().map(prepare)
    }
}

impl Drop for WriteChunkWorkers {
    fn drop(&mut self) {
        self.stop();
    }
}

struct PreparedChunk {
    key: ObjectKey,
    encoded: Vec<u8>,
    index: u64,
    len: u32,
}

pub(crate) struct PreparedFileChunks {
    batch: Vec<PreparedChunk>,
    zero_chunks: Vec<u64>,
    predecessors: Option<(ChunkPredecessorProof, Option<ChunkPredecessorProof>)>,
    pub(crate) retained_manifest: Option<RetainedPatchManifest>,
}

struct ChunkPredecessorProof {
    index: u64,
    source: ChunkPredecessorSource,
}

enum ChunkPredecessorSource {
    Hole,
    Materialized(ContentChunkRef, RawProtectionIdentity),
    Replaced,
}

pub(crate) enum CapturedChunkPredecessors {
    One(CapturedChunkPredecessor),
    ManifestOnly {
        left: CapturedChunkPredecessor,
        right: Option<CapturedChunkPredecessor>,
        read: PreparedMemberReads,
        manifest: PatchManifestRead,
    },
    LeasedOneWithManifest {
        reference: ContentChunkRef,
        birth: RawReceiptIdentity,
        read: PreparedMemberReads,
        manifest: PatchManifestRead,
        other: Option<CapturedChunkPredecessor>,
    },
    Mixed(CapturedChunkPredecessor, CapturedChunkPredecessor),
    MirrorPair(Box<[CapturedChunkPredecessor; 2]>),
    LeasedPair {
        rows: [(ContentChunkRef, RawReceiptIdentity); 2],
        read: PreparedMemberReads,
        manifest: Option<PatchManifestRead>,
    },
}

impl CapturedChunkPredecessors {
    pub(crate) fn resolve(self, inode: InodeId) -> Result<Option<(CapturedChunkPredecessor, Option<CapturedChunkPredecessor>, Option<RetainedPatchManifest>)>> {
        match self {
            Self::One(chunk) => Ok(Some((chunk, None, None))),
            Self::ManifestOnly { left, right, read, manifest } => {
                let Some(payloads) = read.read(None) else { return Ok(None); };
                let Ok([bytes]) = <[_; 1]>::try_from(payloads) else { return Ok(None); };
                Ok(Some((left, right, Some(manifest.verify_layout(&bytes?)?))))
            }
            Self::LeasedOneWithManifest { reference, birth, read, manifest, other } => {
                let Some(payloads) = read.read(None) else { return Ok(None); };
                let Ok([chunk, bytes]) = <[_; 2]>::try_from(payloads) else { return Ok(None); };
                let materialized_index = reference.chunk_index;
                let chunk = CapturedChunkPredecessor::Materialized {
                    reference, birth: RawProtectionIdentity::Singleton(birth), payload: PredecessorChunkPayload::Owned(chunk?),
                };
                let (left, right) = match other {
                    Some(other) if other.index() < materialized_index => (other, Some(chunk)),
                    other => (chunk, other),
                };
                Ok(Some((left, right, Some(manifest.verify_layout(&bytes?)?))))
            }
            Self::MirrorPair(pair) => {
                let [left, right] = *pair;
                let Some(left) = left.verify_mirror_seed(inode)? else { return Ok(None); };
                let Some(right) = right.verify_mirror_seed(inode)? else { return Ok(None); };
                Ok(Some((left, Some(right), None)))
            }
            Self::Mixed(left, right) => {
                // Release the one lease before either side starts encoding.
                let Some(left) = left.read_owned()? else { return Ok(None); };
                let Some(right) = right.read_owned()? else { return Ok(None); };
                Ok(Some((left, Some(right), None)))
            }
            Self::LeasedPair { rows: [left, right], read, manifest } => {
                // Consume both exact reads and release their common lease
                // before either encoder runs. A refusal on either side
                // leaves no prepared image eligible for publication.
                let Some(mut payloads) = read.read(None) else { return Ok(None); };
                let retained = if let Some(manifest) = manifest {
                    let Some(bytes) = payloads.pop() else { return Ok(None); };
                    Some(manifest.verify_layout(&bytes?)?)
                } else { None };
                let Ok([left_bytes, right_bytes]) = <[_; 2]>::try_from(payloads) else {
                    return Ok(None);
                };
                let materialized = |(reference, birth), bytes| CapturedChunkPredecessor::Materialized {
                    reference, birth: RawProtectionIdentity::Singleton(birth), payload: PredecessorChunkPayload::Owned(bytes),
                };
                Ok(Some((materialized(left, left_bytes?), Some(materialized(right, right_bytes?)), retained)))
            }
        }
    }
}

pub(crate) enum CapturedChunkPredecessor {
    Replaced { index: u64 },
    Hole { index: u64, len: usize },
    Materialized {
        reference: ContentChunkRef,
        birth: RawProtectionIdentity,
        payload: PredecessorChunkPayload,
    },
}

pub(crate) enum PredecessorChunkPayload {
    Owned(Vec<u8>),
    Leased(PreparedMemberReads),
    Mirror(Box<PreparedMirrorMetadata>),
    VerifiedMirror(Vec<u8>),
}

impl CapturedChunkPredecessor {
    fn read_mirror_boundary(self, inode: InodeId) -> Option<VerifiedBoundaryRow> {
        let Self::Materialized { reference, birth, payload } = self else { return None; };
        let bytes = payload.decode(inode, &reference).ok().flatten()?;
        Some(VerifiedBoundaryRow { row: reference, birth, bytes })
    }

    fn index(&self) -> u64 {
        match self {
            Self::Hole { index, .. } | Self::Replaced { index } => *index,
            Self::Materialized { reference, .. } => reference.chunk_index,
        }
    }

    fn verify_mirror_seed(self, inode: InodeId) -> Result<Option<Self>> {
        match self {
            // Only a current manifest may supply absence; a failed read is
            // never a hole. The encoder records and rechecks this evidence.
            Self::Hole { .. } => Ok(Some(self)),
            Self::Materialized { reference, birth, payload } => {
                let Some(bytes) = payload.decode(inode, &reference)? else { return Ok(None); };
                Ok(Some(Self::Materialized { reference, birth, payload: PredecessorChunkPayload::VerifiedMirror(bytes) }))
            }
            Self::Replaced { .. } => Ok(None),
        }
    }

    fn read_owned(self) -> Result<Option<Self>> {
        match self {
            Self::Materialized { reference, birth, payload } => Ok(payload.read(&reference)?.map(|bytes| {
                Self::Materialized { reference, birth, payload: PredecessorChunkPayload::Owned(bytes) }
            })),
            hole => Ok(Some(hole)),
        }
    }
}

impl PredecessorChunkPayload {
    fn read(self, reference: &ContentChunkRef) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Owned(bytes) => Ok(Some(bytes)),
            Self::VerifiedMirror(_) => unreachable!("verified seed is already decoded"),
            Self::Mirror(read) => Ok(read.read_with_receipt().and_then(|(bytes, receipt)| {
                (receipt.generation == reference.placement_receipt_generation
                    && bytes.starts_with(&CONTENT_CHUNK_MAGIC)
                    // The compression field follows the magic and version.
                    && bytes.get(10..12) == Some(&[0, 0]))
                    .then_some(bytes)
            })),
            Self::Leased(read) => {
                let Some(mut rows) = read.read(None) else { return Ok(None); };
                Ok(Some(rows.pop().expect("one leased predecessor")?))
            }
        }
    }

    fn decode(self, inode: InodeId, reference: &ContentChunkRef) -> Result<Option<Vec<u8>>> {
        if let Self::VerifiedMirror(bytes) = self {
            return Ok(Some(bytes));
        }
        let speculative = matches!(self, Self::Mirror(_));
        let Some(encoded) = self.read(reference)? else { return Ok(None); };
        if is_dedup_redirect(&encoded) {
            return Ok(None);
        }
        let checked = try_validate_chunk_bytes_with_get(inode, reference, &encoded, |_| Ok(None));
        let Some((chunk, _)) = (if speculative { checked.ok().flatten() } else { checked? }) else {
            if speculative { return Ok(None); }
            return Err(FileSystemError::CorruptState { reason: "invalid predecessor chunk" });
        };
        Ok(Some(chunk.bytes))
    }
}

impl PreparedFileChunks {
    pub(crate) fn encode<'a>(
        record: &InodeRecord,
        extents: impl Iterator<Item = (u64, &'a [u8])> + Clone,
        tail: Option<CapturedChunkPredecessor>,
        policy: &ContentCompressionPolicy,
        overwrite: bool,
    ) -> Result<Option<Self>> {
        let grain = content_chunk_size();
        let chunk_size = u64::from(grain);
        let mut batch = Vec::new();
        let mut zero_chunks = Vec::new();
        let mut extents = extents.peekable();
        let (predecessor, mut seed) = match tail {
            Some(CapturedChunkPredecessor::Replaced { .. }) => return Ok(None),
            Some(CapturedChunkPredecessor::Hole { index, .. }) => {
                (Some(ChunkPredecessorProof { index, source: ChunkPredecessorSource::Hole }), Vec::new())
            }
            Some(CapturedChunkPredecessor::Materialized { reference, birth, payload }) => {
                let Some(bytes) = payload.decode(record.inode_id, &reference)? else { return Ok(None); };
                (Some(ChunkPredecessorProof {
                    index: reference.chunk_index,
                    source: ChunkPredecessorSource::Materialized(reference, birth),
                }), bytes)
            }
            None => (None, Vec::new()),
        };
        let tail = predecessor.as_ref().map(|proof| proof.index);
        let mut scratch = Vec::new();
        let mut index = 0;
        while let Some(&(start, bytes)) = extents.peek() {
            let dirty = index.max(start / chunk_size);
            // Visit the captured chunk in order, even when no dirty extent touches it.
            index = tail.filter(|&tail| index <= tail).map_or(dirty, |tail| dirty.min(tail));
            let is_tail = tail == Some(index);
            let chunk_start = index * chunk_size;
            let chunk_len = content_chunk_len(grain, record.size, index)? as usize;
            let chunk_end = chunk_start + chunk_len as u64;
            let complete = chunk_start.checked_sub(start).and_then(|offset| {
                let offset = offset as usize;
                bytes.get(offset..offset + chunk_len)
            });
            let chunk = if let Some(complete) = complete {
                complete
            } else {
                if is_tail {
                    scratch = std::mem::take(&mut seed);
                } else {
                    scratch.clear();
                }
                scratch.resize(chunk_len, 0);
                for (offset, bytes) in extents.clone().take_while(|(offset, _)| *offset < chunk_end) {
                    overlay_chunk_bytes(grain, index, offset, bytes, &mut scratch)?;
                }
                &scratch
            };
            let sparse = !is_tail || predecessor.as_ref().is_some_and(|tail| matches!(&tail.source, ChunkPredecessorSource::Hole));
            let zero = sparse && chunk.iter().all(|&byte| byte == 0);
            if !zero || overwrite {
                let prepared = match prepare_encoded_chunk(record, index, chunk, policy) {
                    // The guarded writer can skip an unallocated zero without
                    // invoking the codec. Leave that decision to it on error.
                    Err(_) if zero => return Ok(None),
                    encoded => encoded?,
                };
                batch.push(prepared);
                if zero {
                    zero_chunks.push(index);
                }
            }
            while extents.next_if(|(offset, bytes)| offset + bytes.len() as u64 <= chunk_end).is_some() {
            }
            index += 1;
        }
        Ok(Some(Self { batch, zero_chunks, predecessors: predecessor.map(|tail| (tail, None)), retained_manifest: None }))
    }

    pub(crate) fn encode_pair<'a>(
        record: &InodeRecord,
        base_size: u64,
        left: CapturedChunkPredecessor,
        right: CapturedChunkPredecessor,
        extents: impl Iterator<Item = (u64, &'a [u8])> + Clone,
        policy: &ContentCompressionPolicy,
    ) -> Result<Option<Self>> {
        let mut prepared = Self {
            batch: Vec::new(), zero_chunks: Vec::new(),
            predecessors: None,
            retained_manifest: None,
        };
        let grain = content_chunk_size();
        // Merge fully supplied old rows with the two captured rows.
        // Growth handles its new chunks separately, in dirty extent order.
        let pair = [left.index(), right.index()];
        let growing = record.size > base_size;
        let stride = u64::from(grain);
        let mut replacements = extents.clone().flat_map(|(start, bytes)| {
            let end = start + bytes.len() as u64;
            let full_end = if growing {
                end.min(base_size) / stride
            } else if end == record.size {
                end.div_ceil(stride)
            } else {
                end / stride
            };
            start.div_ceil(stride)..full_end
        }).filter(|index| !pair.contains(index)).peekable();
        let mut encode = |chunk| prepared.push_partial_chunk(record, chunk, extents.clone(), policy);
        let mut proofs = [None, None];
        for (proof, captured) in proofs.iter_mut().zip([left, right]) {
            while let Some(index) = replacements.next_if(|&index| index < captured.index()) {
                if encode(CapturedChunkPredecessor::Replaced { index })?.is_none() {
                    return Ok(None);
                }
            }
            *proof = encode(captured)?;
            if proof.is_none() {
                return Ok(None);
            }
        }
        for index in replacements {
            if encode(CapturedChunkPredecessor::Replaced { index })?.is_none() {
                return Ok(None);
            }
        }
        if growing {
            let mut first_new = base_size.div_ceil(stride);
            for (start, bytes) in extents.clone() {
                let end = (start + bytes.len() as u64).div_ceil(stride);
                for index in first_new.max(start / stride)..end {
                    let source = if patch_covers_chunk(grain, record.size, index, start, bytes.len()) {
                        CapturedChunkPredecessor::Replaced { index }
                    } else {
                        let len = content_chunk_len(grain, record.size, index)? as usize;
                        CapturedChunkPredecessor::Hole { index, len }
                    };
                    if encode(source)?.is_none() {
                        return Ok(None);
                    }
                }
                first_new = first_new.max(end);
            }
        }
        let [Some(left), Some(right)] = proofs else { return Ok(None); };
        prepared.predecessors = Some((left, Some(right)));
        Ok(Some(prepared))
    }

    fn push_partial_chunk<'a>(
        &mut self,
        record: &InodeRecord,
        predecessor: CapturedChunkPredecessor,
        extents: impl Iterator<Item = (u64, &'a [u8])>,
        policy: &ContentCompressionPolicy,
    ) -> Result<Option<ChunkPredecessorProof>> {
        let grain = content_chunk_size();
        let index = predecessor.index();
        let chunk_start = content_chunk_start(grain, index)?;
        let chunk_len = content_chunk_len(grain, record.size, index)? as usize;
        let (source, mut image) = match predecessor {
            CapturedChunkPredecessor::Replaced { .. } => (ChunkPredecessorSource::Replaced, Vec::new()),
            CapturedChunkPredecessor::Hole { len, .. } => (ChunkPredecessorSource::Hole, vec![0; len]),
            CapturedChunkPredecessor::Materialized { reference, birth, payload } => {
                let Some(bytes) = payload.decode(record.inode_id, &reference)? else { return Ok(None); };
                (ChunkPredecessorSource::Materialized(reference, birth), bytes)
            }
        };
        let chunk = if matches!(source, ChunkPredecessorSource::Replaced) {
            let Some(bytes) = extents.into_iter().find_map(|(offset, patch)| {
                let start = usize::try_from(chunk_start.checked_sub(offset)?).ok()?;
                patch.get(start..start.checked_add(chunk_len)?)
            }) else { return Ok(None); };
            bytes
        } else {
            // A captured short tail has the old length. Bytes added to
            // that chunk start at zero before applying any dirty extents.
            image.resize(chunk_len, 0);
            for (offset, patch) in extents.take_while(|(offset, _)| *offset < chunk_start + chunk_len as u64) {
                overlay_chunk_bytes(grain, index, offset, patch, &mut image)?;
            }
            &image
        };
        let zero = !matches!(source, ChunkPredecessorSource::Materialized(..)) && chunk.iter().all(|&byte| byte == 0);
        let prepared = match prepare_encoded_chunk(record, index, chunk, policy) {
            Err(_) if zero => return Ok(None),
            encoded => encoded?,
        };
        self.batch.push(prepared);
        if zero {
            self.zero_chunks.push(index);
        }
        Ok(Some(ChunkPredecessorProof { index, source }))
    }

    fn omit_zeros_over_holes(&mut self, old: &ContentManifestObject) {
        if self.zero_chunks.is_empty() {
            return;
        }
        self.batch.retain(|row| self.zero_chunks.binary_search(&row.index).is_err()
            || find_chunk_in_manifest(old, row.index).is_some_and(|chunk| !chunk.is_hole()));
    }
}

// The input is a complete new-file image already owned by writeback. No
// worker reads or mutates the Pool, handles a receipt, or copies the input.
fn prepare_complete_sparse_batch(
    record: &InodeRecord,
    bytes: &[u8],
    compression_policy: &ContentCompressionPolicy,
) -> Result<Vec<PreparedChunk>> {
    let chunk_size = content_chunk_size() as usize;
    let mut batch = Vec::new();
    for (group_index, group) in bytes.chunks(WRITE_WORK_ITEMS * chunk_size).enumerate() {
        let prepared: Vec<_> = group
            .par_chunks(chunk_size)
            .with_min_len(2)
            .enumerate()
            .map(|(slot, chunk)| {
                let index = (group_index * WRITE_WORK_ITEMS + slot) as u64;
                prepare_complete_sparse_chunk(record, index, chunk, compression_policy)
            })
            .collect();
        // Indexed collect retains input order even when a later job finishes
        // first. Return the first error before handing anything to placement.
        for chunk in prepared {
            if let Some(prepared) = chunk? {
                batch.push(prepared);
            }
        }
    }
    Ok(batch)
}

fn prepare_complete_sparse_chunk(
    record: &InodeRecord,
    index: u64,
    bytes: &[u8],
    compression_policy: &ContentCompressionPolicy,
) -> Result<Option<PreparedChunk>> {
    if bytes.iter().all(|&byte| byte == 0) {
        return Ok(None);
    }
    prepare_encoded_chunk(record, index, bytes, compression_policy).map(Some)
}

fn prepare_encoded_chunk(
    record: &InodeRecord,
    index: u64,
    bytes: &[u8],
    compression_policy: &ContentCompressionPolicy,
) -> Result<PreparedChunk> {
    let encoded = encode_content_chunk(record, index, bytes, compression_policy)?;
    let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, index);
    Ok(PreparedChunk { key, encoded, index, len: bytes.len() as u32 })
}

fn sparse_manifest_with_placement(
    grain: u32,
    record: &InodeRecord,
    mut chunks: BTreeMap<u64, ContentChunkRef>,
    prepared: &[PreparedChunk],
    leaves: &[PrepublicationLeaf],
) -> ContentManifestObject {
    assert_eq!(leaves.len(), prepared.len());
    for (chunk, leaf) in prepared.iter().zip(leaves) {
        let chunk_index = chunk.index;
        chunks.insert(
            chunk_index,
            ContentChunkRef {
                chunk_index,
                data_version: record.data_version,
                len: chunk.len,
                checksum: leaf.checksum,
                placement_receipt_generation: leaf.generation,
                small_map_birth: None,
            },
        );
    }
    ContentManifestObject {
        inode_id: record.inode_id,
        data_version: record.data_version,
        file_size: record.size,
        chunk_size: grain,
        chunks: chunks.into_values().collect(),
    }
}

/// The owner has accepted a complete, at most single-chunk new-file image.
/// Keep encoding separate from Pool I/O so the group shares one seal.
pub(crate) struct PreparedSmallFile {
    pub(crate) record: InodeRecord,
    chunk: Option<PreparedChunk>,
}

impl PreparedSmallFile {
    pub(crate) fn new(
        record: InodeRecord,
        bytes: &[u8],
        compression_policy: &ContentCompressionPolicy,
    ) -> Result<Self> {
        debug_assert_eq!(record.size, bytes.len() as u64);
        debug_assert!(record.size <= u64::from(content_chunk_size()));
        let chunk = prepare_complete_sparse_chunk(&record, 0, bytes, compression_policy)?;
        Ok(Self { record, chunk })
    }

    pub(crate) fn has_chunk(&self) -> bool {
        self.chunk.is_some()
    }
}

impl FilesystemContentWriteStore<PoolStoreMut<'_>> {
    pub(crate) fn seal_small_files(
        &mut self,
        files: &[PreparedSmallFile],
    ) -> Result<Vec<ContentWriteOutcome>> {
        let mut leaves = Vec::with_capacity(files.len());
        let mut parents = Vec::with_capacity(files.len());
        for file in files {
            let start = leaves.len();
            if let Some(chunk) = &file.chunk {
                leaves.push((self.keyspace.scope(chunk.key), chunk.encoded.as_slice()));
            }
            parents.push(PrepublicationParent {
                key: self.keyspace.scope(content_object_key_for_version(
                    file.record.inode_id,
                    file.record.data_version,
                )),
                leaves: start..leaves.len(),
            });
        }
        let mut manifests = Vec::with_capacity(files.len());
        let receipts = self.inner.put_prepublication_data_with_parents(
            &leaves,
            &parents,
            |index, leaves| {
                let file = &files[index];
                let manifest = sparse_manifest_with_placement(
                    content_chunk_size(),
                    &file.record,
                    BTreeMap::new(),
                    file.chunk.as_slice(),
                    leaves,
                );
                let bytes = encode_content_manifest_sparse(&manifest);
                manifests.push(manifest);
                bytes
            },
        )?;
        if receipts.len() != files.len()
            || manifests.len() != files.len()
            || receipts
                .iter()
                .zip(&parents)
                .any(|(receipt, parent)| receipt.object_key != parent.key)
        {
            return Err(FileSystemError::CorruptState {
                reason: "grouped file placement returned unexpected parent identities",
            });
        }
        Ok(manifests
            .into_iter()
            .zip(receipts)
            .map(|(manifest, receipt)| ContentWriteOutcome::chunked(manifest, receipt))
            .collect())
    }
}

// Both sparse rewrite paths produce the same immutable graph. Encode its
// parent only after placement has assigned exact identities to its leaves.
fn publish_sparse_patch_batch<S: ContentWriteStore>(
    grain: u32,
    dedup_index: &mut DedupIndex,
    store: &mut S,
    record: &InodeRecord,
    mut chunks: BTreeMap<u64, ContentChunkRef>,
    chunk_batch: Vec<PreparedChunk>,
    #[cfg(feature = "quorum-write")] quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
) -> Result<ContentWriteOutcome> {
    let payloads: Vec<_> = chunk_batch
        .iter()
        .map(|chunk| (chunk.key, chunk.encoded.as_slice()))
        .collect();
    let manifest_key = content_object_key_for_version(record.inode_id, record.data_version);
    let mut prepared = None;
    let receipt =
        store.put_prepublication_data_with_parent(&payloads, manifest_key, |leaves| {
            let manifest = sparse_manifest_with_placement(
                grain,
                record,
                std::mem::take(&mut chunks),
                &chunk_batch,
                leaves,
            );
            let bytes = encode_content_manifest_sparse(&manifest);
            prepared = Some(manifest);
            bytes
        })?;
    dedup_index.record_chunks_written(chunk_batch.len() as u64);
    let manifest = prepared.expect("publishing content encodes its manifest");
    #[cfg(feature = "quorum-write")]
    if let Some(qs) = quorum_store {
        for chunk in &chunk_batch {
            let _ = qs.quorum_put(store.physical_key(chunk.key), &chunk.encoded);
        }
        let _ = qs.quorum_put(
            store.physical_key(manifest_key),
            &encode_content_manifest_sparse(&manifest),
        );
    }
    let mut outcome = ContentWriteOutcome::chunked(manifest, receipt);
    // Strict Pool batch success means readback verified these exact submitted
    // bytes. The parent used the checksum returned for the same input slot,
    // not a cached value from another birth. Redirects and compressed frames
    // still get the strict read.
    if let Some(ContentLayout::Chunked(manifest)) = outcome.receipted_layout() {
        outcome.checked_batch_chunks = chunk_batch.iter().filter_map(|chunk| {
            let birth = store.current_raw_birth(chunk.key)?;
            let reference = find_chunk_in_manifest(manifest, chunk.index)?;
            let frame = crate::encoding::decode_content_chunk_frame(&chunk.encoded).ok()?;
            (chunk.key == content_chunk_object_key_for_version(record.inode_id, record.data_version, chunk.index)
                && !reference.is_hole()
                && frame.algorithm == ContentCompressionAlgorithm::None
                && frame.inode_id == record.inode_id
                && frame.data_version == reference.data_version
                && frame.chunk_index == reference.chunk_index
                && frame.payload.len() == reference.len as usize)
                .then(|| (store.physical_key(chunk.key), reference.clone(), birth))
        }).collect();
    }
    Ok(outcome)
}

fn write_sparse_size_change<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    old_manifest: &ContentManifestObject,
    new_record: &InodeRecord,
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] mut quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
    resize_tail: Option<(&ContentChunkRef, &[u8])>,
) -> Result<ContentWriteOutcome> {
    let new_chunk_count = content_chunk_count(old_manifest.chunk_size, new_record.size)?;
    let max_retained_chunks = usize::try_from(new_chunk_count).unwrap_or(usize::MAX);
    let mut chunks = Vec::with_capacity(old_manifest.chunks.len().min(max_retained_chunks));

    for old_ref in &old_manifest.chunks {
        if old_ref.chunk_index >= new_chunk_count {
            continue;
        }
        let expected_len = content_chunk_len(old_manifest.chunk_size, new_record.size, old_ref.chunk_index)?;
        if old_ref.len == expected_len {
            chunks.push(old_ref.clone());
            continue;
        }
        if old_ref.is_hole() {
            chunks.push(ContentChunkRef::hole(old_ref.chunk_index, expected_len));
            continue;
        }

        let fresh;
        let chunk_bytes = match resize_tail {
            Some((row, bytes)) if row == old_ref && bytes.len() == expected_len as usize => bytes,
            _ => {
                let mut bytes = read_content_chunk_from_write_store(store, new_record.inode_id, old_ref)?.bytes;
                bytes.resize(expected_len as usize, 0);
                fresh = bytes;
                &fresh
            }
        };

        let per_inode_key = content_chunk_object_key_for_version(
            new_record.inode_id,
            new_record.data_version,
            old_ref.chunk_index,
        );
        let encoded = encode_chunk_with_dedup(
            dedup_enabled,
            store,
            new_record,
            old_ref.chunk_index,
            chunk_bytes,
            dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            compression_policy,
        )?;
        dedup_index.record_chunk_written();
        let checksum = checksum64(&encoded);
        let chunk_receipt = store.put_with_receipt(per_inode_key, &encoded)?;
        #[cfg(feature = "quorum-write")]
        if let Some(ref mut qs) = quorum_store {
            let _ = qs.quorum_put(store.physical_key(per_inode_key), &encoded);
        }
        chunks.push(ContentChunkRef {
            chunk_index: old_ref.chunk_index,
            data_version: new_record.data_version,
            len: expected_len,
            checksum,
            placement_receipt_generation: chunk_receipt.generation,
            small_map_birth: None,
        });
    }

    let manifest = ContentManifestObject {
        inode_id: new_record.inode_id,
        data_version: new_record.data_version,
        file_size: new_record.size,
        chunk_size: old_manifest.chunk_size,
        chunks,
    };
    let manifest_key = content_object_key_for_version(new_record.inode_id, new_record.data_version);
    let manifest_encoded = encode_content_manifest_sparse(&manifest);
    let manifest_receipt = store.put_with_receipt(manifest_key, &manifest_encoded)?;
    #[cfg(feature = "quorum-write")]
    if let Some(ref mut qs) = quorum_store {
        let _ = qs.quorum_put(store.physical_key(manifest_key), &manifest_encoded);
    }
    Ok(ContentWriteOutcome::chunked(manifest, manifest_receipt))
}

#[allow(clippy::too_many_arguments)]
fn write_sparse_size_changing_overlay<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    old_layout: &ContentLayout,
    old_manifest: &ContentManifestObject,
    old_record: &InodeRecord,
    new_record: &InodeRecord,
    overlay_offset: u64,
    overlay_bytes: &[u8],
    dedup_index: &mut DedupIndex,
    #[cfg(feature = "quorum-write")] mut quorum_store: Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >,
    compression_policy: &ContentCompressionPolicy,
) -> Result<ContentWriteOutcome> {
    let new_chunk_count = content_chunk_count(old_manifest.chunk_size, new_record.size)?;
    let mut chunks_by_index = BTreeMap::new();

    for old_ref in &old_manifest.chunks {
        if old_ref.chunk_index >= new_chunk_count {
            continue;
        }
        let new_len = content_chunk_len(old_manifest.chunk_size, new_record.size, old_ref.chunk_index)?;
        let chunk_start = content_chunk_start(old_manifest.chunk_size, old_ref.chunk_index)?;
        let chunk_end =
            chunk_start
                .checked_add(u64::from(new_len))
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
        if range_intersects_overlay(chunk_start, chunk_end, overlay_offset, overlay_bytes)? {
            continue;
        }
        if old_ref.len == new_len {
            chunks_by_index.insert(old_ref.chunk_index, old_ref.clone());
            continue;
        }
        if old_ref.is_hole() {
            chunks_by_index.insert(
                old_ref.chunk_index,
                ContentChunkRef::hole(old_ref.chunk_index, new_len),
            );
            continue;
        }

        let mut chunk_bytes = vec![0_u8; new_len as usize];
        copy_old_content_into_chunk(
            store,
            old_layout,
            old_record.size,
            old_ref.chunk_index,
            &mut chunk_bytes,
        )?;
        let per_inode_key = content_chunk_object_key_for_version(
            new_record.inode_id,
            new_record.data_version,
            old_ref.chunk_index,
        );
        let encoded = encode_chunk_with_dedup(
            dedup_enabled,
            store,
            new_record,
            old_ref.chunk_index,
            &chunk_bytes,
            dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            compression_policy,
        )?;
        dedup_index.record_chunk_written();
        let checksum = checksum64(&encoded);
        let chunk_receipt = store.put_with_receipt(per_inode_key, &encoded)?;
        #[cfg(feature = "quorum-write")]
        if let Some(ref mut qs) = quorum_store {
            let _ = qs.quorum_put(store.physical_key(per_inode_key), &encoded);
        }
        chunks_by_index.insert(
            old_ref.chunk_index,
            ContentChunkRef {
                chunk_index: old_ref.chunk_index,
                data_version: new_record.data_version,
                len: chunk_bytes.len() as u32,
                checksum,
                placement_receipt_generation: chunk_receipt.generation,
                small_map_birth: None,
            },
        );
    }

    if let Some((first_overlay_chunk, last_overlay_chunk)) =
        overlay_chunk_index_bounds(old_manifest.chunk_size, new_record.size, overlay_offset, overlay_bytes.len())?
    {
        for chunk_index in first_overlay_chunk..=last_overlay_chunk {
            let chunk_len = content_chunk_len(old_manifest.chunk_size, new_record.size, chunk_index)? as usize;
            let old_chunk_is_sparse_zero = find_chunk_in_manifest(old_manifest, chunk_index)
                .is_none_or(ContentChunkRef::is_hole);
            if old_chunk_is_sparse_zero
                && overlay_chunk_writes_only_zeros(
                    old_manifest.chunk_size,
                    chunk_index,
                    chunk_len as u32,
                    overlay_offset,
                    overlay_bytes,
                )?
            {
                continue;
            }

            let mut chunk_bytes = vec![0_u8; chunk_len];
            copy_old_content_into_chunk(
                store,
                old_layout,
                old_record.size,
                chunk_index,
                &mut chunk_bytes,
            )?;
            overlay_chunk_bytes(old_manifest.chunk_size, chunk_index, overlay_offset, overlay_bytes, &mut chunk_bytes)?;
            if old_chunk_is_sparse_zero && chunk_bytes.iter().all(|byte| *byte == 0) {
                continue;
            }

            let per_inode_key = content_chunk_object_key_for_version(
                new_record.inode_id,
                new_record.data_version,
                chunk_index,
            );
            let encoded = encode_chunk_with_dedup(
                dedup_enabled,
                store,
                new_record,
                chunk_index,
                &chunk_bytes,
                dedup_index,
                #[cfg(feature = "quorum-write")]
                &mut quorum_store,
                compression_policy,
            )?;
            dedup_index.record_chunk_written();
            let checksum = checksum64(&encoded);
            let chunk_receipt = store.put_with_receipt(per_inode_key, &encoded)?;
            #[cfg(feature = "quorum-write")]
            if let Some(ref mut qs) = quorum_store {
                let _ = qs.quorum_put(store.physical_key(per_inode_key), &encoded);
            }
            chunks_by_index.insert(
                chunk_index,
                ContentChunkRef {
                    chunk_index,
                    data_version: new_record.data_version,
                    len: chunk_bytes.len() as u32,
                    checksum,
                    placement_receipt_generation: chunk_receipt.generation,
                    small_map_birth: None,
                },
            );
        }
    }

    let manifest = ContentManifestObject {
        inode_id: new_record.inode_id,
        data_version: new_record.data_version,
        file_size: new_record.size,
        chunk_size: old_manifest.chunk_size,
        chunks: chunks_by_index.into_values().collect(),
    };
    let manifest_key = content_object_key_for_version(new_record.inode_id, new_record.data_version);
    let manifest_encoded = encode_content_manifest_sparse(&manifest);
    let manifest_receipt = store.put_with_receipt(manifest_key, &manifest_encoded)?;
    #[cfg(feature = "quorum-write")]
    if let Some(ref mut qs) = quorum_store {
        let _ = qs.quorum_put(store.physical_key(manifest_key), &manifest_encoded);
    }
    Ok(ContentWriteOutcome::chunked(manifest, manifest_receipt))
}

pub(crate) fn write_chunked_content_with_overlay<S: ContentWriteStore>(
    request: WriteChunkedContentOverlay<'_, S>,
) -> Result<ContentWriteOutcome> {
    let WriteChunkedContentOverlay {
        dedup_enabled,
        store,
        inode_id,
        old_record,
        new_record,
        overlay_offset,
        overlay_bytes,
        allow_holes,
        confirmed_resize_layout,
        resize_tail,
        dedup_index,
        #[cfg(feature = "quorum-write")]
        mut quorum_store,
        compression_policy,
    } = request;
    let fresh;
    let old_layout = match confirmed_resize_layout {
        Some(layout) if allow_holes && overlay_bytes.is_empty() => layout,
        _ => {
            fresh = read_content_layout_from_write_store(store, inode_id, old_record)?;
            &fresh
        }
    };
    if allow_holes && overlay_bytes.is_empty() {
        if let ContentLayout::Chunked(old_manifest) = old_layout {
            return write_sparse_size_change(
                dedup_enabled,
                store,
                old_manifest,
                new_record,
                dedup_index,
                #[cfg(feature = "quorum-write")]
                quorum_store,
                compression_policy,
                resize_tail,
            );
        }
    }
    if allow_holes && old_record.size == new_record.size && !overlay_bytes.is_empty() {
        if let ContentLayout::Chunked(old_manifest) = old_layout {
            return write_same_size_sparse_overlay(
                dedup_enabled,
                store,
                old_layout,
                old_manifest,
                old_record,
                new_record,
                overlay_offset,
                overlay_bytes,
                dedup_index,
                #[cfg(feature = "quorum-write")]
                quorum_store,
                compression_policy,
            );
        }
    }
    if allow_holes && old_record.size != new_record.size && !overlay_bytes.is_empty() {
        if let ContentLayout::Chunked(old_manifest) = old_layout {
            return write_sparse_size_changing_overlay(
                dedup_enabled,
                store,
                old_layout,
                old_manifest,
                old_record,
                new_record,
                overlay_offset,
                overlay_bytes,
                dedup_index,
                #[cfg(feature = "quorum-write")]
                quorum_store,
                compression_policy,
            );
        }
    }
    let chunk_count = content_chunk_count(old_layout.write_chunk_size(), new_record.size)?;
    let mut chunks = Vec::new();
    for chunk_index in 0..chunk_count {
        if let Some(retained) = retained_content_chunk_ref(
            old_layout,
            old_record.size,
            new_record.size,
            overlay_offset,
            overlay_bytes,
            chunk_index,
        )? {
            chunks.push(retained);
            continue;
        }

        if allow_holes {
            // Preserve sparse holes that the write doesn't touch. Chunks that
            // have no old data and no overlay stay absent from the manifest and
            // consume no capacity.
            let cstart = content_chunk_start(old_layout.write_chunk_size(), chunk_index)?;
            let cend = cstart
                .checked_add(u64::from(content_chunk_len(old_layout.write_chunk_size(), new_record.size, chunk_index)?))
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            if !range_intersects_overlay(cstart, cend, overlay_offset, overlay_bytes)? {
                let can_skip_hole = match old_layout {
                    ContentLayout::Chunked(manifest) => {
                        find_chunk_in_manifest(manifest, chunk_index).is_none()
                            || cstart >= old_record.size
                    }
                    ContentLayout::Inline(_) => cstart >= old_record.size,
                };
                if can_skip_hole {
                    continue;
                }
            }
        }

        let chunk_len = content_chunk_len(old_layout.write_chunk_size(), new_record.size, chunk_index)? as usize;
        let mut chunk_bytes = vec![0_u8; chunk_len];
        copy_old_content_into_chunk(
            store,
            old_layout,
            old_record.size,
            chunk_index,
            &mut chunk_bytes,
        )?;
        overlay_chunk_bytes(old_layout.write_chunk_size(), chunk_index, overlay_offset, overlay_bytes, &mut chunk_bytes)?;
        // Hole (sparse) chunk detection: if the entire chunk lies beyond the old
        // file size and no overlay touches it, record a hole instead of storing zeros.
        // The hole marker keeps sparse truncation O(1) without materializing data.
        let chunk_start = content_chunk_start(old_layout.write_chunk_size(), chunk_index)?;
        let is_beyond_old = chunk_start >= old_record.size;
        let is_overlay_empty = overlay_bytes.is_empty()
            || !range_intersects_overlay(
                chunk_start,
                chunk_start + chunk_bytes.len() as u64,
                overlay_offset,
                overlay_bytes,
            )?;
        if allow_holes && is_beyond_old && is_overlay_empty {
            debug_assert!(
                chunk_bytes.iter().all(|&b| b == 0),
                "hole chunk must be all zeros"
            );
            chunks.push(ContentChunkRef::hole(chunk_index, chunk_bytes.len() as u32));
            continue;
        }
        let per_inode_key = content_chunk_object_key_for_version(
            new_record.inode_id,
            new_record.data_version,
            chunk_index,
        );
        let encoded = encode_chunk_with_dedup(
            dedup_enabled,
            store,
            new_record,
            chunk_index,
            &chunk_bytes,
            dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            compression_policy,
        )?;
        dedup_index.record_chunk_written();
        let checksum = checksum64(&encoded);
        let chunk_receipt = store.put_with_receipt(per_inode_key, &encoded)?;
        #[cfg(feature = "quorum-write")]
        if let Some(ref mut qs) = quorum_store {
            let _ = qs.quorum_put(store.physical_key(per_inode_key), &encoded);
        }
        chunks.push(ContentChunkRef {
            chunk_index,
            data_version: new_record.data_version,
            len: chunk_bytes.len() as u32,
            checksum,
            placement_receipt_generation: chunk_receipt.generation,
            small_map_birth: None,
        });
    }
    let manifest = ContentManifestObject {
        inode_id: new_record.inode_id,
        data_version: new_record.data_version,
        file_size: new_record.size,
        chunk_size: old_layout.write_chunk_size(),
        chunks,
    };
    let manifest_key = content_object_key_for_version(new_record.inode_id, new_record.data_version);
    let manifest_encoded = encode_content_manifest_sparse(&manifest);
    let manifest_receipt = store.put_with_receipt(manifest_key, &manifest_encoded)?;
    #[cfg(feature = "quorum-write")]
    if let Some(ref mut qs) = quorum_store {
        let _ = qs.quorum_put(store.physical_key(manifest_key), &manifest_encoded);
    }
    Ok(ContentWriteOutcome::chunked(manifest, manifest_receipt))
}

pub(crate) fn write_chunked_content_with_patch_batch<S: ContentWriteStore>(
    request: WriteChunkedContentPatchBatch<'_, S>,
) -> Result<ContentWriteOutcome> {
    let old_layout =
        read_content_layout_from_write_store(request.store, request.inode_id, request.old_record)?;
    write_chunked_content_with_patch_batch_from_layout(request, &old_layout)
}

// Every touched predecessor chunk must be supplied in full. A growing short
// predecessor tail must be replaced, since its old length cannot stay selected.
// Partial writes into wholly new chunks can be overlaid on zeros. Extents
// arrive in file order; charge the union of their touched chunk ranges.
pub(crate) fn detached_replacement_bytes(
    grain: u32,
    base_size: u64,
    size: u64,
    extents: impl IntoIterator<Item = (u64, usize)>,
) -> Option<u64> {
    let grain = u64::from(grain);
    if base_size > size {
        return None;
    }
    let tail_start = base_size - base_size % grain;
    let mut tail_supplied = base_size == size || tail_start == base_size;
    let mut reaches_eof = base_size == size;
    let mut total = 0_u64;
    let mut previous_end = 0;
    let mut charged_end = 0;
    for (start, len) in extents {
        let len = len as u64;
        let end = start.checked_add(len)?;
        let chunk_start = start - start % grain;
        let last_chunk_start = (end.saturating_sub(1) / grain) * grain;
        if len == 0 || start < previous_end || end > size
            || (start != chunk_start && chunk_start < base_size)
            || (end != size && end % grain != 0 && last_chunk_start < base_size)
        {
            return None;
        }
        tail_supplied |= start <= tail_start && tail_start < end;
        reaches_eof |= end == size;
        let chunk_end = end.saturating_add((grain - end % grain) % grain).min(size);
        total = total.checked_add(chunk_end - chunk_start.max(charged_end))?;
        previous_end = end;
        charged_end = chunk_end;
    }
    (tail_supplied && reaches_eof && total != 0).then_some(total)
}

// Grow a short tail using an ordered, bounded set of dirty extents. Charge
// that tail and every touched chunk once, even across a large sparse gap.
pub(crate) fn short_tail_growth(
    grain: u32, eof: u64, next: u64, extents: impl ExactSizeIterator<Item = (u64, usize)>,
) -> Option<(u64, u64)> {
    let grain = u64::from(grain);
    if eof % grain == 0 || next <= eof || extents.len() == 0 {
        return None;
    }
    let index = eof / grain;
    let tail_start = index * grain;
    let tail_end = tail_start.saturating_add(grain).min(next);
    let mut charged_end = tail_end;
    let mut charge = charged_end - tail_start;
    let mut previous_end = 0;
    for (start, len) in extents {
        let end = start.checked_add(len as u64)?;
        if len == 0 || start < previous_end || end > next {
            return None;
        }
        // A patch covering the entire growing tail takes the replacement
        // path and must not require reading the old tail.
        if start <= tail_start && end >= tail_end {
            return None;
        }
        let chunk_start = start - start % grain;
        let chunk_end = end.saturating_add((grain - end % grain) % grain).min(next);
        if start < tail_start {
            // Before the captured tail, each touched chunk must be supplied in full.
            let prefix_end = end.min(tail_start);
            if start != chunk_start || prefix_end % grain != 0 {
                return None;
            }
            charge = charge.checked_add(prefix_end - start)?;
        }
        if chunk_end > charged_end {
            charge = charge.checked_add(chunk_end - chunk_start.max(charged_end))?;
            charged_end = chunk_end;
        }
        if charge > 3 * grain {
            return None;
        }
        previous_end = end;
    }
    (previous_end == next).then_some((index, charge))
}

// For aligned growth only partially covered old chunks need a seed.
// Full replacements and bytes beyond EOF come from the dirty extents.
pub(crate) fn aligned_growth_with_old_patch(
    grain: u32,
    eof: u64,
    next: u64,
    extents: impl Iterator<Item = (u64, usize)>,
) -> Option<(u64, u64)> {
    let stride = u64::from(grain);
    if eof % stride != 0 || next <= eof {
        return None;
    }
    let mut seed = None;
    let mut previous_end = 0;
    let mut charged_end = 0;
    let mut bytes = 0_u64;
    for (start, len) in extents {
        let end = start.checked_add(len as u64)?;
        if len == 0 || start < previous_end || end > next {
            return None;
        }
        if start < eof {
            // Only the two edges can leave old bytes uncovered. Reject
            // a distinct seed; a full replacement needs no receipt read.
            let old_end = end.min(eof);
            for edge in [start, old_end] {
                if edge % stride != 0 && *seed.get_or_insert(edge / stride) != edge / stride {
                    return None;
                }
            }
        }
        let chunk_start = start - start % stride;
        let chunk_end = end.saturating_add((stride - end % stride) % stride).min(next);
        bytes = bytes.checked_add(chunk_end - chunk_start.max(charged_end))?;
        if bytes > 3 * stride {
            return None;
        }
        previous_end = end;
        charged_end = chunk_end;
    }
    (previous_end == next).then_some((seed?, bytes))
}

// Match one or three touched chunks with exactly one partial chunk.
// Two touched chunks keep the paired path.
pub(crate) fn partial_existing_chunk(
    grain: u32, eof: u64, next: u64, extents: impl Iterator<Item = (u64, usize)>,
) -> Option<(u64, u64)> {
    if eof != next {
        return None;
    }
    let grain = u64::from(grain);
    let mut previous_end = None;
    let mut previous_chunk = None;
    let mut touched = 0;
    let mut bytes = 0_u64;
    let mut seed = None;
    for (start, len) in extents {
        let end = start.checked_add(len as u64)?;
        if len == 0 || end > eof || previous_end.is_some_and(|stop| start <= stop) {
            return None;
        }
        for index in start / grain..=(end - 1) / grain {
            if previous_chunk == Some(index) {
                continue;
            }
            touched += 1;
            if touched > 3 {
                return None;
            }
            let chunk_start = index * grain;
            let chunk_end = chunk_start.saturating_add(grain).min(eof);
            // Strictly separated extents cannot collectively fill a chunk.
            if (start > chunk_start || end < chunk_end) && seed.replace(index).is_some() {
                return None;
            }
            bytes = bytes.checked_add(chunk_end - chunk_start)?;
            previous_chunk = Some(index);
        }
        previous_end = Some(end);
    }
    (touched != 2).then_some((seed?, bytes))
}

// Overwrite can add up to two full replacements to a pair of partial
// chunks, provided the fourth chunk is short. Growth permits two partial
// old chunks and at most two new chunks. With two new chunks the final
// chunk must be short. A growing short tail counts as one captured
// chunk even if no extent touches it.
pub(crate) fn partial_chunk_pair(
    grain: u32, eof: u64, next: u64, extents: impl Iterator<Item = (u64, usize)>,
) -> Option<(u64, u64, u64)> {
    let stride = u64::from(grain);
    let growing = next > eof;
    if next < eof {
        return None;
    }
    let tail = eof / stride;
    let short_tail = eof % stride != 0;
    let mut chunks = [(0, false); 4];
    let mut count = 0;
    let mut previous_end = None;
    let chunk_bytes = |index: u64| (next - index * stride).min(stride);
    for (start, len) in extents {
        let end = start.checked_add(len as u64)?;
        if len == 0 || end > next || previous_end.is_some_and(|stop| start <= stop) {
            return None;
        }
        for index in start / stride..=(end - 1) / stride {
            if count > 0 && chunks[count - 1].0 == index {
                // A separated later extent cannot fill the gap it leaves.
                continue;
            }
            let covered_size = if growing && short_tail && index == tail { eof } else { next };
            *chunks.get_mut(count)? = (index, patch_covers_chunk(grain, covered_size, index, start, len));
            count += 1;
        }
        previous_end = Some(end);
    }
    if growing {
        if previous_end != Some(next) {
            return None;
        }
        return match &chunks[..count] {
            &[(left, false), (right, false)]
                if short_tail && right == tail && (next - 1) / stride == tail =>
            {
                Some((left, right, stride + chunk_bytes(right)))
            }
            &[(_, true), (left, false), (right, false)]
            | &[(left, false), (_, true), (right, false)]
                if short_tail && right == tail && (next - 1) / stride == tail =>
            {
                Some((left, right, 2 * stride + chunk_bytes(right)))
            }
            &[(left, false), (new, _)] if short_tail && left < tail && tail < new => {
                Some((left, tail, 2 * stride + chunk_bytes(new)))
            }
            &[(full, true), (left, false), (new, _)]
            | &[(left, false), (full, true), (new, _)]
                if short_tail && left.max(full) < tail && tail < new && chunk_bytes(new) < stride =>
            {
                Some((left, tail, 3 * stride + chunk_bytes(new)))
            }
            &[(left, false), (right, false), (new, _)]
                if (if short_tail { right == tail } else { right < tail && new >= tail })
                    && new == (next - 1) / stride =>
            {
                Some((left, right, 2 * stride + chunk_bytes(new)))
            }
            &[(left, false), (first, _), (last, _)]
                if short_tail && left < tail && tail < first && chunk_bytes(last) < stride =>
            {
                Some((left, tail, 3 * stride + chunk_bytes(last)))
            }
            &[(left, false), (right, false), (first, _), (last, _)]
                if (if short_tail { right == tail } else { right < tail && tail <= first })
                    && chunk_bytes(last) < stride =>
            {
                Some((left, right, 3 * stride + chunk_bytes(last)))
            }
            &[(full, true), (left, false), (right, false), (new, _)]
            | &[(left, false), (full, true), (right, false), (new, _)]
            | &[(left, false), (right, false), (full, true), (new, _)]
                if (if short_tail { right == tail && full < tail } else { right.max(full) < tail && new >= tail })
                    && chunk_bytes(new) < stride =>
            {
                Some((left, right, 3 * stride + chunk_bytes(new)))
            }
            _ => None,
        };
    }
    match &chunks[..count] {
        &[(left, full_left), (right, full_right)] if !full_left || !full_right => {
            Some((left, right, chunk_bytes(left) + chunk_bytes(right)))
        }
        &[(full, true), (left, false), (right, false)]
        | &[(left, false), (full, true), (right, false)]
        | &[(left, false), (right, false), (full, true)] => {
            Some((left, right, chunk_bytes(left) + chunk_bytes(full) + chunk_bytes(right)))
        }
        [_, _, _, (last, _)] if chunk_bytes(*last) < stride => {
            let mut partial = chunks.iter().filter_map(|&(index, full)| (!full).then_some(index));
            let (left, right) = (partial.next()?, partial.next()?);
            partial.next().is_none().then_some((left, right, 3 * stride + chunk_bytes(*last)))
        }
        _ => None,
    }
}

pub(crate) fn patch_covers_chunk(grain: u32, size: u64, index: u64, start: u64, len: usize) -> bool {
    let grain = u64::from(grain);
    let Some(base) = index.checked_mul(grain) else { return false; };
    base < size && start <= base && start.saturating_add(len as u64) >= base.saturating_add(grain).min(size)
}

pub(crate) fn write_mounted_content_with_patch_batch(
    request: WriteChunkedContentPatchBatch<'_, FilesystemContentWriteStore<PoolStoreMut<'_>>>,
    predecessor: &MountedPatchPredecessor,
    prepared: Option<PreparedFileChunks>,
) -> Result<ContentWriteOutcome> {
    if request.store.keyspace() != predecessor.keyspace
        || request.inode_id != predecessor.inode_id
        || request.old_record.inode_id != predecessor.inode_id
        || request.old_record.data_version != predecessor.data_version
        || request.old_record.size != predecessor.file_size
    {
        return Err(FileSystemError::CorruptState {
            reason: "mounted patch predecessor no longer matches the write authority",
        });
    }
    if let (Some(mut prepared), ContentLayout::Chunked(old)) = (prepared, predecessor.layout()) {
        let grain = content_chunk_size();
        let inherited = if old.chunk_size != grain {
            None
        } else if predecessor.file_size == 0 && old.chunks.is_empty() {
            Some(BTreeMap::new())
        } else {
            let size = request.new_record.size;
            let grain_bytes = u64::from(grain);
            let tail_growth = short_tail_growth(grain, predecessor.file_size, size,
                request.patches.iter().map(|patch| (patch.offset, patch.bytes.len())),
            ).map(|(index, _)| index);
            // Growth replaces the short tail even when the dirty range
            // doesn't touch it. Do not select any skipped chunk in between.
            let mut covered_end = 0;
            let mut touched = request.patches.iter().flat_map(|patch| {
                let first = patch.offset / grain_bytes;
                let end = patch.offset.saturating_add(patch.bytes.len() as u64).div_ceil(grain_bytes);
                let range = first.max(covered_end)..end;
                covered_end = end;
                range
            }).peekable();
            let mut growing_tail = (size > predecessor.file_size && predecessor.file_size % grain_bytes != 0)
                .then_some(predecessor.file_size / grain_bytes);
            let replaced = std::iter::from_fn(|| {
                if let Some(tail) = growing_tail {
                    if touched.peek().is_none_or(|&index| tail <= index) {
                        growing_tail = None;
                        if touched.peek() == Some(&tail) {
                            touched.next();
                        }
                        return Some(tail);
                    }
                }
                touched.next()
            });
            let matches_live = |captured: &ChunkPredecessorProof| match &captured.source {
                ChunkPredecessorSource::Replaced => request.patches.iter().any(|patch|
                    patch_covers_chunk(grain, size, captured.index, patch.offset, patch.bytes.len())),
                ChunkPredecessorSource::Materialized(reference, birth) => {
                    let key = content_chunk_object_key_for_version(predecessor.inode_id, reference.data_version, captured.index);
                    find_chunk_in_manifest(old, captured.index) == Some(reference)
                        && request.store.inner.raw_protection_birth(request.store.physical_key(key)).as_ref() == Some(birth)
                }
                ChunkPredecessorSource::Hole => find_chunk_in_manifest(old, captured.index).is_none_or(ContentChunkRef::is_hole),
            };
            let exact = match (&prepared.predecessors, request.patches) {
                (Some((first, None)), _) if tail_growth == Some(first.index) => matches_live(first),
                (Some((first, None)), patches) => {
                    let extents = || patches.iter().map(|patch| (patch.offset, patch.bytes.len()));
                    let index = if size > predecessor.file_size {
                        aligned_growth_with_old_patch(grain, predecessor.file_size, size, extents())
                            .map(|(index, _)| index)
                    } else {
                        partial_existing_chunk(grain, predecessor.file_size, size, extents())
                            .map(|(index, _)| index)
                    };
                    index == Some(first.index) && matches_live(first)
                }
                (Some((first, Some(right))), patches) => {
                    partial_chunk_pair(grain, predecessor.file_size, size,
                        patches.iter().map(|patch| (patch.offset, patch.bytes.len())),
                    ).is_some_and(|(left, last, _)| left == first.index && last == right.index)
                        && matches_live(first) && matches_live(right)
                }
                (None, _) => detached_replacement_bytes(
                    grain, predecessor.file_size, size,
                    request.patches.iter().map(|patch| (patch.offset, patch.bytes.len())),
                ).is_some(),
            };
            if exact && replaced.eq(prepared.batch.iter().map(|row| row.index)) {
                // Every replaced row is present. Retain the exact old rows
                // outside that set and let the publisher seal the new ones.
                Some(old.chunks.iter()
                    .filter(|chunk| prepared.batch.binary_search_by_key(&chunk.chunk_index, |row| row.index).is_err())
                    .map(|chunk| (chunk.chunk_index, chunk.clone()))
                    .collect())
            } else {
                None
            }
        };
        if let Some(inherited) = inherited {
            prepared.omit_zeros_over_holes(old);
            return publish_sparse_patch_batch(
                grain,
                request.dedup_index,
                request.store,
                request.new_record,
                inherited,
                prepared.batch,
                #[cfg(feature = "quorum-write")]
                None,
            );
        }
    }
    write_chunked_content_with_patch_batch_from_layout(request, predecessor.layout())
}

fn write_chunked_content_with_patch_batch_from_layout<S: ContentWriteStore>(
    request: WriteChunkedContentPatchBatch<'_, S>,
    old_layout: &ContentLayout,
) -> Result<ContentWriteOutcome> {
    let WriteChunkedContentPatchBatch {
        dedup_enabled,
        store,
        inode_id: _,
        old_record,
        new_record,
        patches,
        allow_holes,
        dedup_index,
        #[cfg(feature = "quorum-write")]
        quorum_store,
        compression_policy,
        workers,
    } = request;
    if allow_holes {
        // The general patch path needs old bytes, dedup and/or quorum state.
        // Only a complete, large new file bypasses that shared work.
        let independent = !dedup_enabled;
        #[cfg(feature = "quorum-write")]
        let independent = independent && quorum_store.is_none();
        let chunk_size = content_chunk_size() as usize;
        if let [patch] = patches {
            if independent
                && old_record.size == 0
                && old_layout.write_chunk_size() as usize == chunk_size
                && patch.offset == 0
                && patch.bytes.len() as u64 == new_record.size
                && patch.bytes.len() >= (4 * chunk_size).max(512 * 1024)
            {
                let ready_chunks = patch.bytes.len().div_ceil(chunk_size);
                let prepared = workers.and_then(|worker| worker.prepare(ready_chunks, |pool| {
                    pool.install(|| prepare_complete_sparse_batch(new_record, patch.bytes, compression_policy))
                }));
                if let Some(prepared) = prepared {
                    let batch = prepared?;
                    return publish_sparse_patch_batch(
                        content_chunk_size(),
                        dedup_index,
                        store,
                        new_record,
                        BTreeMap::new(),
                        batch,
                        #[cfg(feature = "quorum-write")]
                        None,
                    );
                }
            }
        }
        return match old_layout {
            ContentLayout::Chunked(old_manifest) => write_sparse_patch_batch(
                dedup_enabled,
                store,
                old_layout,
                old_manifest,
                old_record,
                new_record,
                patches,
                dedup_index,
                #[cfg(feature = "quorum-write")]
                quorum_store,
                compression_policy,
            ),
            ContentLayout::Inline(_) => write_inline_sparse_patch_batch(
                dedup_enabled,
                store,
                old_layout,
                old_record,
                new_record,
                patches,
                dedup_index,
                #[cfg(feature = "quorum-write")]
                quorum_store,
                compression_policy,
            ),
        };
    }
    Err(FileSystemError::Unsupported {
        operation: "chunked content patch batch",
        reason: "batch writeback optimization requires sparse-hole authority",
    })
}

pub(crate) fn punch_covers_whole_chunks(offset: u64, length: u64, eof: u64, grain: u64) -> bool {
    length != 0 && offset % grain == 0 && (length % grain == 0 || length == eof.saturating_sub(offset))
}

fn punch_boundary_indices(offset: u64, length: u64, eof: u64, grain: u64) -> Option<[Option<u64>; 2]> {
    if length == 0 {
        return None;
    }
    let end = offset.checked_add(length)?;
    let first = offset / grain;
    let last = (end - 1) / grain;
    // EOF can complete a short final chunk without an aligned end.
    match (offset % grain != 0, end != eof && end % grain != 0) {
        (true, true) => Some([Some(first), (first != last).then_some(last)]),
        (true, false) => Some([Some(first), None]),
        (false, true) => Some([Some(last), None]),
        (false, false) => None,
    }
}

pub(crate) fn punch_hole_content<S: ContentWriteStore>(
    request: PunchHoleContent<'_, S>,
) -> Result<ContentWriteOutcome> {
    let PunchHoleContent {
        store,
        inode_id,
        old_record,
        verified_layout,
        verified_edges,
        new_record,
        hole_offset,
        hole_length,
        #[cfg(feature = "quorum-write")]
        mut quorum_store,
        compression_policy,
    } = request;
    let fresh;
    let old_layout = match verified_layout {
        Some(layout) => layout,
        None => {
            fresh = read_content_layout_from_write_store(store, inode_id, old_record)?;
            &fresh
        }
    };

    let chunk_size = old_layout.write_chunk_size();
    let hole_end = hole_offset.saturating_add(hole_length);
    let zero = |chunk_start: u64, bytes: &mut [u8]| {
        let len = bytes.len() as u64;
        let first = hole_offset.saturating_sub(chunk_start).min(len) as usize;
        let last = hole_end.saturating_sub(chunk_start).min(len) as usize;
        bytes[first..last].fill(0);
    };
    if let ContentLayout::Inline(content) = old_layout {
        if old_record.size == new_record.size {
            let mut bytes = content.bytes.clone();
            zero(0, &mut bytes);
            let key = content_object_key_for_version(new_record.inode_id, new_record.data_version);
            let encoded = encode_content(new_record, &bytes);
            store.put_with_receipt(key, &encoded)?;
            return Ok(ContentWriteOutcome {
                layout: decode_content_layout(&encoded)?,
                // Inline rewrites retain the existing deferred trim path.
                has_persisted_receipt_authority: false,
                checked_batch_chunks: Vec::new(),
            });
        }
    }

    let write_chunk = |store: &mut S,
                       index,
                       bytes: &[u8],
                       #[cfg(feature = "quorum-write")] quorum_store: &mut Option<
        &mut tidefs_quorum_write_runtime::QuorumObjectStore,
    >|
     -> Result<ContentChunkRef> {
        let encoded = encode_content_chunk(new_record, index, bytes, compression_policy)?;
        let checksum = checksum64(&encoded);
        let key = content_chunk_object_key_for_version(
            new_record.inode_id,
            new_record.data_version,
            index,
        );
        let receipt = store.put_with_receipt(key, &encoded)?;
        #[cfg(feature = "quorum-write")]
        if let Some(qs) = quorum_store {
            let _ = qs.quorum_put(store.physical_key(key), &encoded);
        }
        Ok(ContentChunkRef {
            chunk_index: index,
            data_version: new_record.data_version,
            len: bytes.len() as u32,
            checksum,
            placement_receipt_generation: receipt.generation,
            small_map_birth: None,
        })
    };
    let mut chunks = Vec::new();
    match old_layout {
        ContentLayout::Inline(content) => {
            // Growing inline content must not allocate the sparse gap as an
            // inline body. Turn only old bytes into chunks and keep holes absent.
            for (index, old) in content.bytes.chunks(chunk_size as usize).enumerate() {
                let index = index as u64;
                let len = content_chunk_len(chunk_size, new_record.size, index)? as usize;
                let mut bytes = old.to_vec();
                bytes.resize(len, 0);
                zero(content_chunk_start(chunk_size, index)?, &mut bytes);
                if bytes.iter().any(|&byte| byte != 0) {
                    chunks.push(write_chunk(
                        store,
                        index,
                        &bytes,
                        #[cfg(feature = "quorum-write")]
                        &mut quorum_store,
                    )?);
                }
            }
        }
        ContentLayout::Chunked(old_manifest) => {
            let total_chunks = content_chunk_count(chunk_size, new_record.size)?;
            // Walk only rows present in the authenticated predecessor. Once
            // the old tail crosses a chunk boundary, its stored length changes.
            for old_ref in &old_manifest.chunks {
                let index = old_ref.chunk_index;
                if index >= total_chunks {
                    continue;
                }
                let start = content_chunk_start(chunk_size, index)?;
                let len = content_chunk_len(chunk_size, new_record.size, index)?;
                let old_end = start + u64::from(old_ref.len.min(len));
                let overlaps = start < hole_end && hole_offset < old_end;
                if overlaps && hole_offset <= start && old_end <= hole_end {
                    continue;
                }
                if old_ref.is_hole() {
                    chunks.push(ContentChunkRef::hole(index, len));
                } else if !overlaps && len == old_ref.len {
                    chunks.push(old_ref.clone());
                } else {
                    let mut bytes = match verified_edges
                        .into_iter()
                        .flatten()
                        .find(|(row, bytes)| *row == old_ref && bytes.len() == row.len as usize)
                    {
                        Some((_, bytes)) => bytes.to_vec(),
                        None => {
                            read_content_chunk_from_write_store(store, inode_id, old_ref)?.bytes
                        }
                    };
                    bytes.resize(len as usize, 0);
                    zero(start, &mut bytes);
                    chunks.push(write_chunk(
                        store,
                        index,
                        &bytes,
                        #[cfg(feature = "quorum-write")]
                        &mut quorum_store,
                    )?);
                }
            }
        }
    }

    let manifest = ContentManifestObject {
        inode_id: new_record.inode_id,
        data_version: new_record.data_version,
        file_size: new_record.size,
        chunk_size,
        chunks,
    };
    let manifest_key = content_object_key_for_version(new_record.inode_id, new_record.data_version);
    let manifest_encoded = encode_content_manifest_sparse(&manifest);
    let receipt = store.put_with_receipt(manifest_key, &manifest_encoded)?;
    #[cfg(feature = "quorum-write")]
    if let Some(ref mut qs) = quorum_store {
        let _ = qs.quorum_put(store.physical_key(manifest_key), &manifest_encoded);
    }
    Ok(ContentWriteOutcome::chunked(manifest, receipt))
}

pub(crate) fn retained_content_chunk_ref(
    old_layout: &ContentLayout,
    old_size: u64,
    new_size: u64,
    overlay_offset: u64,
    overlay_bytes: &[u8],
    chunk_index: u64,
) -> Result<Option<ContentChunkRef>> {
    let ContentLayout::Chunked(manifest) = old_layout else {
        return Ok(None);
    };
    let Some(old_ref) = find_chunk_in_manifest(manifest, chunk_index) else {
        return Ok(None);
    };
    let new_len = content_chunk_len(manifest.chunk_size, new_size, chunk_index)?;
    if old_ref.len != new_len {
        return Ok(None);
    }
    let chunk_start = content_chunk_start(manifest.chunk_size, chunk_index)?;
    let chunk_end =
        chunk_start
            .checked_add(u64::from(new_len))
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
    if chunk_end > old_size {
        return Ok(None);
    }
    if range_intersects_overlay(chunk_start, chunk_end, overlay_offset, overlay_bytes)? {
        return Ok(None);
    }
    Ok(Some(old_ref.clone()))
}

pub(crate) fn copy_old_content_into_chunk<S: ContentWriteStore + ?Sized>(
    store: &S,
    old_layout: &ContentLayout,
    old_size: u64,
    chunk_index: u64,
    chunk_bytes: &mut [u8],
) -> Result<()> {
    let chunk_start = content_chunk_start(old_layout.write_chunk_size(), chunk_index)?;
    if chunk_start >= old_size || chunk_bytes.is_empty() {
        return Ok(());
    }
    let available = old_size.saturating_sub(chunk_start);
    let copy_len = chunk_bytes
        .len()
        .min(usize::try_from(available).unwrap_or(usize::MAX));
    let old_bytes = read_content_range_from_write_store(store, old_layout, chunk_start, copy_len)?;
    chunk_bytes[..old_bytes.len()].copy_from_slice(&old_bytes);
    Ok(())
}

pub(crate) fn overlay_chunk_bytes(
    grain: u32,
    chunk_index: u64,
    overlay_offset: u64,
    overlay_bytes: &[u8],
    chunk_bytes: &mut [u8],
) -> Result<()> {
    if overlay_bytes.is_empty() || chunk_bytes.is_empty() {
        return Ok(());
    }
    let chunk_start = content_chunk_start(grain, chunk_index)?;
    let chunk_end =
        chunk_start
            .checked_add(chunk_bytes.len() as u64)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
    let overlay_end = overlay_offset
        .checked_add(overlay_bytes.len() as u64)
        .ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
    let start = chunk_start.max(overlay_offset);
    let end = chunk_end.min(overlay_end);
    if start >= end {
        return Ok(());
    }
    let chunk_dst =
        usize::try_from(start - chunk_start).map_err(|_| FileSystemError::SizeOverflow {
            requested: start - chunk_start,
        })?;
    let overlay_src =
        usize::try_from(start - overlay_offset).map_err(|_| FileSystemError::SizeOverflow {
            requested: start - overlay_offset,
        })?;
    let len = usize::try_from(end - start).map_err(|_| FileSystemError::SizeOverflow {
        requested: end - start,
    })?;
    chunk_bytes[chunk_dst..chunk_dst + len]
        .copy_from_slice(&overlay_bytes[overlay_src..overlay_src + len]);
    Ok(())
}

pub(crate) fn overlay_chunk_writes_only_zeros(
    grain: u32,
    chunk_index: u64,
    chunk_len: u32,
    overlay_offset: u64,
    overlay_bytes: &[u8],
) -> Result<bool> {
    if overlay_bytes.is_empty() || chunk_len == 0 {
        return Ok(true);
    }
    let chunk_start = content_chunk_start(grain, chunk_index)?;
    let chunk_end =
        chunk_start
            .checked_add(u64::from(chunk_len))
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
    let overlay_end = overlay_offset
        .checked_add(overlay_bytes.len() as u64)
        .ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
    let start = chunk_start.max(overlay_offset);
    let end = chunk_end.min(overlay_end);
    if start >= end {
        return Ok(true);
    }
    let overlay_src =
        usize::try_from(start - overlay_offset).map_err(|_| FileSystemError::SizeOverflow {
            requested: start - overlay_offset,
        })?;
    let len = usize::try_from(end - start).map_err(|_| FileSystemError::SizeOverflow {
        requested: end - start,
    })?;
    Ok(overlay_bytes[overlay_src..overlay_src + len]
        .iter()
        .all(|byte| *byte == 0))
}

pub(crate) fn read_chunked_content(
    store: &LocalObjectStore,
    manifest: &ContentManifestObject,
    file_size: u64,
    pool: Option<&Pool>,
) -> Result<Vec<u8>> {
    read_chunked_content_with(manifest, file_size, |inode_id, chunk_ref| {
        read_content_chunk_from_store(store, inode_id, chunk_ref, pool)
    })
}

fn read_chunked_content_with(
    manifest: &ContentManifestObject,
    file_size: u64,
    read_chunk: impl FnMut(InodeId, &ContentChunkRef) -> Result<ContentChunkObject>,
) -> Result<Vec<u8>> {
    let capacity = usize::try_from(file_size).map_err(|_| FileSystemError::SizeOverflow {
        requested: file_size,
    })?;
    read_manifest_range(manifest, 0, capacity, read_chunk)
}

#[cfg(test)]
pub(crate) fn read_content_range_from_layout(
    store: &LocalObjectStore,
    layout: &ContentLayout,
    offset: u64,
    len: usize,
    pool: Option<&Pool>,
) -> Result<Vec<u8>> {
    read_content_range_with(layout, offset, len, |inode_id, chunk_ref| {
        read_content_chunk_from_store(store, inode_id, chunk_ref, pool)
    })
}

fn read_content_range_from_write_store<S: ContentWriteStore + ?Sized>(
    store: &S,
    layout: &ContentLayout,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>> {
    read_content_range_with(layout, offset, len, |inode_id, chunk_ref| {
        read_content_chunk_from_write_store(store, inode_id, chunk_ref)
    })
}

fn read_content_range_with(
    layout: &ContentLayout,
    offset: u64,
    len: usize,
    read_chunk: impl FnMut(InodeId, &ContentChunkRef) -> Result<ContentChunkObject>,
) -> Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    match layout {
        ContentLayout::Inline(content) => {
            let start = usize::try_from(offset)
                .map_err(|_| FileSystemError::SizeOverflow { requested: offset })?;
            let end = start
                .checked_add(len)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            if end > content.bytes.len() {
                return Err(FileSystemError::CorruptState {
                    reason: "inline content range exceeds object size",
                });
            }
            Ok(content.bytes[start..end].to_vec())
        }
        ContentLayout::Chunked(manifest) => read_manifest_range(manifest, offset, len, read_chunk),
    }
}

/// The manifest is validated before reaching the reader. A missing interval is
/// sparse; an error fetching a named frame is never a sparse interval.
fn read_manifest_range(
    manifest: &ContentManifestObject,
    offset: u64,
    len: usize,
    mut read_chunk: impl FnMut(InodeId, &ContentChunkRef) -> Result<ContentChunkObject>,
) -> Result<Vec<u8>> {
    read_manifest_bytes_range(manifest, offset, len, |ino, row| read_chunk(ino, row).map(|chunk| chunk.bytes))
}

fn read_manifest_bytes_range<B: AsRef<[u8]>>(
    manifest: &ContentManifestObject,
    offset: u64,
    len: usize,
    mut read_chunk: impl FnMut(InodeId, &ContentChunkRef) -> Result<B>,
) -> Result<Vec<u8>> {
    let end = offset
        .checked_add(len as u64)
        .filter(|end| *end <= manifest.file_size)
        .ok_or(FileSystemError::CorruptState {
            reason: "content range exceeds manifest size",
        })?;
    if len == 0 {
        return Ok(Vec::new());
    }
    let grain = u64::from(manifest.chunk_size);
    let first = manifest.chunks.partition_point(|row| row.chunk_index < offset / grain);
    let mut out = Vec::with_capacity(len);
    for row in &manifest.chunks[first..] {
        let start = row
            .chunk_index
            .checked_mul(grain)
            .ok_or(FileSystemError::SizeOverflow { requested: u64::MAX })?;
        if start >= end {
            break;
        }
        if row.is_hole() {
            continue;
        }
        let chunk = read_chunk(manifest.inode_id, row)?;
        let chunk = chunk.as_ref();
        if chunk.len() != row.len as usize {
            return Err(FileSystemError::CorruptState {
                reason: "content frame length differs from manifest",
            });
        }
        let from = offset.saturating_sub(start) as usize;
        let to = (end - start).min(u64::from(row.len)) as usize;
        let bytes = chunk.get(from..to).ok_or(FileSystemError::CorruptState {
            reason: "content range lies outside the referenced frame",
        })?;
        out.resize(start.saturating_sub(offset) as usize, 0);
        out.extend_from_slice(bytes);
    }
    out.resize(len, 0);
    Ok(out)
}

pub(crate) fn range_intersects_overlay(
    start: u64,
    end: u64,
    overlay_offset: u64,
    overlay_bytes: &[u8],
) -> Result<bool> {
    let overlay_end = overlay_offset
        .checked_add(overlay_bytes.len() as u64)
        .ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
    Ok(!overlay_bytes.is_empty() && start < overlay_end && overlay_offset < end)
}

pub(crate) fn overlay_chunk_index_bounds(
    grain: u32,
    file_size: u64,
    overlay_offset: u64,
    overlay_len: usize,
) -> Result<Option<(u64, u64)>> {
    if file_size == 0 || overlay_len == 0 || overlay_offset >= file_size {
        return Ok(None);
    }
    let overlay_len = u64::try_from(overlay_len).map_err(|_| FileSystemError::SizeOverflow {
        requested: u64::MAX,
    })?;
    let overlay_end = overlay_offset
        .checked_add(overlay_len)
        .ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?
        .min(file_size);
    if overlay_end <= overlay_offset {
        return Ok(None);
    }
    let chunk_size = grain as u64;
    Ok(Some((
        overlay_offset / chunk_size,
        (overlay_end - 1) / chunk_size,
    )))
}

/// Find a chunk reference in a (possibly sparse) manifest by chunk_index.
pub(crate) fn find_chunk_in_manifest(
    manifest: &ContentManifestObject,
    chunk_index: u64,
) -> Option<&ContentChunkRef> {
    manifest
        .chunks
        .binary_search_by_key(&chunk_index, |chunk| chunk.chunk_index)
        .ok()
        .map(|index| &manifest.chunks[index])
}

pub(crate) fn content_chunk_count(grain: u32, size: u64) -> Result<u64> {
    if size == 0 {
        Ok(0)
    } else {
        Ok((size - 1) / grain as u64 + 1)
    }
}

pub(crate) fn content_chunk_len(grain: u32, file_size: u64, chunk_index: u64) -> Result<u32> {
    let chunk_start = content_chunk_start(grain, chunk_index)?;
    if chunk_start >= file_size {
        return Err(FileSystemError::CorruptState {
            reason: "content chunk starts beyond file size",
        });
    }
    let remaining = file_size - chunk_start;
    let len = remaining.min(grain as u64);
    u32::try_from(len).map_err(|_| FileSystemError::SizeOverflow { requested: len })
}

pub(crate) fn content_chunk_start(grain: u32, chunk_index: u64) -> Result<u64> {
    chunk_index
        .checked_mul(grain as u64)
        .ok_or(FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })
}

// ── Reflink (cross-file zero-copy clone via content-addressed dedup) ──

// Only prepare a bounded ordinary clone; large, transformed or occupied
// writes keep the serial path and do not hold extra encoded leaves.
const COPY_LEAF_LIMIT: usize = 8;
const COPY_PAYLOAD_LIMIT: u64 = 1024 * 1024;

pub(crate) fn try_seal_mirrored_clone(
    pool: &mut Pool,
    dataset_id: DatasetId,
    source: &ContentLayout,
    dest: &InodeRecord,
    compression_policy: &ContentCompressionPolicy,
) -> Result<bool> {
    let ContentLayout::Chunked(source) = source else {
        return Ok(false);
    };
    if compression_policy.algorithm != ContentCompressionAlgorithm::None
        || source.chunks.len() > COPY_LEAF_LIMIT
        || source.file_size > COPY_PAYLOAD_LIMIT
    {
        return Ok(false);
    }
    let keyspace = FilesystemObjectKeyspace::new(dataset_id);
    let mut parent = None;
    let mut keys = [ObjectKey::from_bytes32([0; 32]); COPY_LEAF_LIMIT];
    let mut count = 0;
    let planned = std::iter::once_with(|| {
        *parent.insert(keyspace.scope(content_object_key_for_version(
            dest.inode_id,
            dest.data_version,
        )))
    })
    .chain(
        source
            .chunks
            .iter()
            .filter(|reference| !reference.is_hole())
            .map(|reference| {
                let key = keyspace.scope(content_chunk_object_key_for_version(
                    dest.inode_id,
                    dest.data_version,
                    reference.chunk_index,
                ));
                keys[count] = key;
                count += 1;
                key
            }),
    );
    let shape = || {
        let mut bytes = crate::encoding::manifest_wire_len(source.chunks.len() as u64)
            .expect("bounded manifest wire length");
        let mut leaves = 0;
        for row in source.chunks.iter().filter(|row| !row.is_hole()) {
            leaves += 1;
            bytes += crate::encoding::chunk_wire_len(u64::from(row.len));
        }
        if leaves == 0 {
            return (0, 0);
        }
        (leaves + 1, bytes)
    };
    if !pool.can_stage_fresh_raw_mirror_data(shape, planned) {
        return Ok(false);
    }
    let parent = parent.expect("vacancy checked the dependent manifest");

    let mut store = FilesystemContentWriteStore::new(pool.pool_store_mut(), dataset_id);
    let mut leaves: [Vec<u8>; COPY_LEAF_LIMIT] = std::array::from_fn(|_| Vec::new());
    let mut manifest = ContentManifestObject {
        inode_id: dest.inode_id,
        data_version: dest.data_version,
        file_size: dest.size,
        chunk_size: source.chunk_size,
        chunks: Vec::with_capacity(source.chunks.len()),
    };
    let mut index = 0;
    for reference in &source.chunks {
        if reference.is_hole() {
            manifest.chunks.push(reference.clone());
            continue;
        }
        let chunk = read_content_chunk_from_write_store(&store, source.inode_id, reference)?;
        let encoded = encode_content_chunk(
            dest,
            reference.chunk_index,
            &chunk.bytes,
            compression_policy,
        )?;
        manifest.chunks.push(ContentChunkRef {
            chunk_index: reference.chunk_index,
            data_version: dest.data_version,
            len: reference.len,
            checksum: IntegrityDigest64(0),
            placement_receipt_generation: 0,
            small_map_birth: None,
        });
        leaves[index] = encoded;
        index += 1;
    }
    let inputs: [(ObjectKey, &[u8]); COPY_LEAF_LIMIT] =
        std::array::from_fn(|i| (keys[i], leaves[i].as_slice()));
    store
        .inner
        .put_prepublication_data_with_parent(&inputs[..count], parent, |leaves| {
            assert_eq!(leaves.len(), count);
            for (reference, leaf) in manifest
                .chunks
                .iter_mut()
                .filter(|reference| !reference.is_hole())
                .zip(leaves)
            {
                reference.placement_receipt_generation = leaf.generation;
                reference.checksum = leaf.checksum;
            }
            encode_content_manifest(&manifest)
        })?;
    Ok(true)
}

/// Clone all content chunks from `source_record` to `dest_record`.
///
/// With dedup enabled, the destination stores redirects to the same canonical
/// chunks as the source. With dedup disabled, source chunks are decoded and
/// re-encoded under the destination inode/version because chunk envelopes carry
/// inode identity.
///
/// This is the storage-level primitive that powers FICLONE/copy_file_range
/// same-filesystem reflink and snapshot-clone writable forks.
pub(crate) fn reflink_chunked_content<S: ContentWriteStore>(
    dedup_enabled: bool,
    store: &mut S,
    source_record: &InodeRecord,
    source_layout: ContentLayout,
    dest_record: &InodeRecord,
    dedup_index: &mut DedupIndex,
    compression_policy: &ContentCompressionPolicy,
) -> Result<()> {
    let source_inode_id = source_record.inode_id;
    match source_layout {
        ContentLayout::Inline(content) => {
            // Inline content cannot be shared at the chunk level; write the
            // entire content as a new inline object for the destination.
            store.put(
                content_object_key_for_version(dest_record.inode_id, dest_record.data_version),
                &crate::encoding::encode_content(dest_record, &content.bytes),
            )?;
        }
        ContentLayout::Chunked(ref manifest) => {
            // For every chunk in the source manifest, store destination-owned
            // content or a dedup redirect at the destination's per-inode chunk
            // key.
            let mut dest_chunks: Vec<ContentChunkRef> = Vec::with_capacity(manifest.chunks.len());

            if !dedup_enabled {
                // Dedup disabled: decode the source payload and re-encode it
                // for the destination inode/version. The encoded chunk envelope
                // carries inode identity, so copying source bytes verbatim
                // would make committed-root validation reject the destination.
                for src_chunk_ref in &manifest.chunks {
                    if src_chunk_ref.is_hole() {
                        dest_chunks.push(ContentChunkRef::hole(
                            src_chunk_ref.chunk_index,
                            src_chunk_ref.len,
                        ));
                        continue;
                    }
                    let src_chunk =
                        read_content_chunk_from_write_store(store, source_inode_id, src_chunk_ref)?;
                    let dest_chunk_key = content_chunk_object_key_for_version(
                        dest_record.inode_id,
                        dest_record.data_version,
                        src_chunk_ref.chunk_index,
                    );
                    let dest_encoded = encode_content_chunk(
                        dest_record,
                        src_chunk_ref.chunk_index,
                        &src_chunk.bytes,
                        compression_policy,
                    )?;
                    let chunk_receipt = store.put_with_receipt(dest_chunk_key, &dest_encoded)?;
                    dest_chunks.push(ContentChunkRef {
                        chunk_index: src_chunk_ref.chunk_index,
                        data_version: dest_record.data_version,
                        len: src_chunk_ref.len,
                        checksum: checksum64(&dest_encoded),
                        placement_receipt_generation: chunk_receipt.generation,
                        small_map_birth: None,
                    });
                }
                let dest_manifest = ContentManifestObject {
                    inode_id: dest_record.inode_id,
                    data_version: dest_record.data_version,
                    file_size: dest_record.size,
                    chunk_size: manifest.chunk_size,
                    chunks: dest_chunks,
                };
                store.put(
                    content_object_key_for_version(dest_record.inode_id, dest_record.data_version),
                    &encode_content_manifest(&dest_manifest),
                )?;
                return Ok(());
            }

            // Dedup enabled: use content-addressed redirects as the clone
            // primitive.
            for src_chunk_ref in &manifest.chunks {
                if src_chunk_ref.is_hole() {
                    dest_chunks.push(ContentChunkRef::hole(
                        src_chunk_ref.chunk_index,
                        src_chunk_ref.len,
                    ));
                    continue;
                }
                let source_chunk =
                    read_content_chunk_from_write_store(store, source_inode_id, src_chunk_ref)?;
                let fingerprint = crate::encoding::compute_content_fingerprint(&source_chunk.bytes);
                let canonical_key = content_dedup_object_key(&fingerprint);
                let canonical_exists = match store.get(canonical_key)? {
                    Some(canonical_bytes) => {
                        let _ = validate_dedup_canonical_payload(
                            canonical_key,
                            &canonical_bytes,
                            fingerprint,
                        )?;
                        true
                    }
                    None => false,
                };
                if canonical_exists {
                    let keyspace = store.keyspace();
                    let _ = crate::dedup_refcount::DedupRefCount::increment_in_keyspace(
                        store.raw_store_mut(),
                        &fingerprint,
                        keyspace,
                    );
                } else {
                    let canonical_bytes = encode_content_chunk(
                        source_record,
                        src_chunk_ref.chunk_index,
                        &source_chunk.bytes,
                        compression_policy,
                    )?;
                    store.put(canonical_key, &canonical_bytes)?;
                    let keyspace = store.keyspace();
                    crate::dedup_refcount::DedupRefCount::init_in_keyspace(
                        store.raw_store_mut(),
                        &fingerprint,
                        keyspace,
                    )?;
                }

                // Record the fingerprint in the local dedup index so future
                // writes within this session can also share it.
                dedup_index.insert(fingerprint, canonical_key);

                // Write the redirect at the destination's per-inode key.
                let dest_chunk_key = content_chunk_object_key_for_version(
                    dest_record.inode_id,
                    dest_record.data_version,
                    src_chunk_ref.chunk_index,
                );
                let redirect = crate::encoding::encode_dedup_redirect(canonical_key);
                let chunk_receipt = store.put_with_receipt(dest_chunk_key, &redirect)?;

                // The destination stores a dedup redirect at its per-inode
                // key. The checksum must reflect the redirect bytes, not the
                // source chunk's bytes, so that transaction manifest
                // validation passes.
                dest_chunks.push(ContentChunkRef {
                    chunk_index: src_chunk_ref.chunk_index,
                    data_version: dest_record.data_version,
                    len: src_chunk_ref.len,
                    checksum: checksum64(&redirect),
                    placement_receipt_generation: chunk_receipt.generation,
                    small_map_birth: None,
                });
            }

            let dest_manifest = ContentManifestObject {
                inode_id: dest_record.inode_id,
                data_version: dest_record.data_version,
                file_size: dest_record.size,
                chunk_size: manifest.chunk_size,
                chunks: dest_chunks,
            };
            store.put(
                content_object_key_for_version(dest_record.inode_id, dest_record.data_version),
                &encode_content_manifest(&dest_manifest),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_local_object_store::pool::{PoolConfig, PoolProperties};
    use tidefs_local_object_store::{
        DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, StoreOptions,
    };
    use tidefs_types_vfs_core::{Generation, NodeKind};

    #[test]
    #[cfg(not(feature = "policy-observation"))]
    fn detached_append_tail_rejects_bad_checksum_and_frame() {
        use crate::{LocalFileSystem, RootAuthenticationKey};
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices(
            dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
        ).unwrap();
        fs.create_file("/file", 0o600).unwrap();
        let inode = fs.stat("/file").unwrap().inode_id;
        let grain = content_chunk_size() as usize;
        let eof = 2 * grain + grain / 2;
        let prior = vec![0x31; eof];
        fs.write_file_by_inode(inode, 0, &prior).unwrap();
        fs.sync_inode(inode).unwrap();
        let committed = fs.inode(inode).unwrap();
        let suffix = [0x52; 4096];
        fs.write_file_by_inode(inode, eof as u64, &suffix).unwrap();
        let live = fs.inode(inode).unwrap();
        // A busy lease is not a reason to block while owning the Pool.
        let reader = fs.mounted_content_reader();
        let Some(CapturedChunkPredecessors::One(CapturedChunkPredecessor::Materialized { reference: held_row, payload: held, .. })) = reader.capture_chunk_predecessors(inode, &committed, 2, None, None, None).unwrap() else {
            panic!("expected a materialized tail");
        };
        assert!(matches!(held, PredecessorChunkPayload::Leased(_)));
        let Some(CapturedChunkPredecessors::One(CapturedChunkPredecessor::Materialized { reference: guarded_row, payload: guarded, .. })) = reader.capture_chunk_predecessors(inode, &committed, 2, None, None, None).unwrap() else {
            panic!("expected a materialized tail");
        };
        assert!(matches!(guarded, PredecessorChunkPayload::Owned(_)));
        assert_eq!(held_row, guarded_row);
        assert_eq!(held.read(&held_row).unwrap(), guarded.read(&guarded_row).unwrap());
        for recalculate_checksum in [false, true] {
            let Some(CapturedChunkPredecessors::One(CapturedChunkPredecessor::Materialized { mut reference, birth, payload })) = reader
                .capture_chunk_predecessors(inode, &committed, 2, None, None, None).unwrap() else {
                panic!("expected a materialized tail");
            };
            assert!(matches!(payload, PredecessorChunkPayload::Leased(_)));
            let mut encoded = payload.read(&reference).unwrap().unwrap();
            encoded[0] ^= 1;
            if recalculate_checksum {
                reference.checksum = checksum64(&encoded);
            }
            let tail = CapturedChunkPredecessor::Materialized { reference, birth, payload: PredecessorChunkPayload::Owned(encoded) };
            assert!(matches!(PreparedFileChunks::encode(
                &live, std::iter::once((committed.size, suffix.as_slice())), Some(tail), &ContentCompressionPolicy::default(), true,
            ), Err(FileSystemError::CorruptState { reason: "invalid predecessor chunk" })));
        }
        assert!(fs.has_buffered_file_state(inode));
        assert_eq!(fs.inode(inode).unwrap().data_version, live.data_version);
        fs.flush_write_buffer(inode).unwrap();
        fs.sync_inode(inode).unwrap();
        assert_eq!(fs.read_file("/file").unwrap(), [prior.as_slice(), &suffix].concat());
    }

    fn temp_store(label: &str) -> LocalObjectStore {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-content-{label}-{nanos}-{}",
            std::process::id()
        ));
        LocalObjectStore::open(root).expect("open temp object store")
    }

    fn temp_pool(label: &str) -> Pool {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-content-pool-{label}-{nanos}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        let config = PoolConfig {
            name: "testpool".into(),
            root_path: root,
            devices: vec![DeviceConfig {
                media_class: Default::default(),
                path: data_dir.clone(),
                backing: DeviceBacking::DirectoryObjectStoreCompat,
                class: DeviceClass::Data,
                kind: DeviceKind::Single { path: data_dir },
                encryption: None,
                compression: None,
            }],
        };
        Pool::create(
            config,
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .expect("create temp pool")
    }

    struct RoutedReadStore {
        raw: LocalObjectStore,
        routed: BTreeMap<ObjectKey, Vec<u8>>,
        read_error_key: Option<ObjectKey>,
    }

    impl ContentWriteStore for RoutedReadStore {
        fn get(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
            if self.read_error_key == Some(key) {
                return Err(FileSystemError::CorruptState {
                    reason: "routed canonical read failure",
                });
            }
            if let Some(bytes) = self.routed.get(&key) {
                return Ok(Some(bytes.clone()));
            }
            Ok(self.raw.get(key)?)
        }

        fn put_with_receipt(&mut self, key: ObjectKey, payload: &[u8]) -> Result<PlacementReceipt> {
            <LocalObjectStore as ContentWriteStore>::put_with_receipt(&mut self.raw, key, payload)
        }

        fn put(&mut self, key: ObjectKey, payload: &[u8]) -> Result<StoredObject> {
            <LocalObjectStore as ContentWriteStore>::put(&mut self.raw, key, payload)
        }

        fn raw_store(&self) -> &LocalObjectStore {
            &self.raw
        }

        fn raw_store_mut(&mut self) -> &mut LocalObjectStore {
            &mut self.raw
        }
    }

    fn test_record(inode_id: u64, data_version: u64, size: u64) -> InodeRecord {
        InodeRecord {
            dir_storage_kind: 0,
            inode_id: InodeId::new(inode_id),
            generation: Generation(1),
            facets: NodeKind::File.to_facets(),
            mode: 0o644,
            uid: 0,
            gid: 0,
            nlink: 1,
            size,
            data_version,
            metadata_version: data_version,
            posix_time: PosixTimeRecord::now(),
            xattr_storage_kind: 0,
            xattrs: BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
            rdev: 0,
        }
    }

    #[test]
    fn detached_manifest_window_checks_all_rows_and_limits_retained_entries() {
        let chunk_size = 128 * 1024;
        let size = 1024 * u64::from(chunk_size) + 1;
        let record = test_record(77, 3, size);
        let mut manifest = ContentManifestObject {
            inode_id: record.inode_id,
            data_version: record.data_version,
            file_size: size,
            chunk_size,
            chunks: (0..=1024)
                .filter(|&i| i != 3)
                .map(|i| ContentChunkRef {
                    chunk_index: i,
                    data_version: 2,
                    len: if i == 1024 { 1 } else { chunk_size },
                    checksum: IntegrityDigest64(i),
                    placement_receipt_generation: i + 19,
                    small_map_birth: None,
                })
                .collect(),
        };
        let offset = 2 * u64::from(chunk_size);
        let bytes = encode_content_manifest_sparse(&manifest);
        let read = |bytes: &[u8], len| decode_detached_manifest_window((&record).into(), bytes, offset, len);
        let projected = read(&bytes, 4 * chunk_size as usize).unwrap().unwrap();
        let expected = decode_content_manifest(&bytes).unwrap();
        validate_content_manifest(record.inode_id, &record, &expected).unwrap();
        assert_eq!(projected.chunks, expected.chunks[2..5]);
        assert_eq!(projected.chunks.capacity(), 4);
        assert!(read(&bytes, 9 * chunk_size as usize).unwrap().is_none());

        // A complete last row is required even if the request never reads it.
        for missing in 1..=8 {
            let short = &bytes[..bytes.len() - missing];
            assert!(read(short, 4 * chunk_size as usize).is_err());
            assert!(decode_content_manifest(short).is_err());
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(read(&trailing, 4 * chunk_size as usize).is_err());
        manifest.chunks.last_mut().unwrap().len = 2;
        let invalid = encode_content_manifest_sparse(&manifest);
        assert!(read(&invalid, 4 * chunk_size as usize).is_err());
        assert!(read(&invalid, 9 * chunk_size as usize).is_err());
    }

    #[test]
    fn patch_batch_full_last_overlay_needs_no_predecessor_bytes() {
        let chunk = content_chunk_size() as usize;
        let old_record = test_record(2, 1, (chunk + 13) as u64);
        let new_record = test_record(2, 2, (chunk + 13) as u64);
        let old_key = content_chunk_object_key_for_version(old_record.inode_id, 1, 1);
        let mut store = RoutedReadStore {
            raw: temp_store("refused-predecessor-bytes"),
            routed: BTreeMap::new(),
            read_error_key: Some(old_key),
        };
        let prior = ContentManifestObject {
            inode_id: old_record.inode_id,
            data_version: old_record.data_version,
            file_size: old_record.size,
            chunk_size: content_chunk_size(),
            chunks: vec![ContentChunkRef {
                chunk_index: 1,
                data_version: old_record.data_version,
                len: 13,
                checksum: checksum64(b"some old data"),
                placement_receipt_generation: 1,
                small_map_birth: None,
            }],
        };
        let layout = ContentLayout::Chunked(prior.clone());
        let mut patch = |patches: &[ContentOverlayPatch<'_>]| {
            write_sparse_patch_batch(
                false,
                &mut store,
                &layout,
                &prior,
                &old_record,
                &new_record,
                patches,
                &mut DedupIndex::new(),
                #[cfg(feature = "quorum-write")]
                None,
                &ContentCompressionPolicy::off(),
            )
        };
        // Missing the final byte cannot succeed by silently zeroing it.
        assert!(matches!(patch(&[ContentOverlayPatch {
            offset: chunk as u64,
            bytes: b"abcdefghijkl",
        }]), Err(FileSystemError::CorruptState { reason: "routed canonical read failure" })));
        // Patch starts outside the final chunk and crosses the boundary.
        // Earlier partial data must lose to the later complete overlay.
        let result = patch(&[
            ContentOverlayPatch { offset: chunk as u64 + 3, bytes: b"prior" },
            ContentOverlayPatch { offset: chunk as u64 - 2, bytes: b"xy0123456789ABC" },
        ]).unwrap();
        let ContentLayout::Chunked(manifest) = result.layout else { panic!("expected chunks") };
        let replacement = read_content_chunk_from_write_store(&store, new_record.inode_id, &manifest.chunks[1]).unwrap();
        assert_eq!(replacement.bytes, b"0123456789ABC");
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn inline_dedup_helper_routes_duplicate_chunk_through_dedup_authority() {
        let mut store = temp_store("inline-dedup-authority");
        let record = test_record(2, 1, u64::from(content_chunk_size()));
        let payload = vec![0x5a; content_chunk_size() as usize];
        let mut dedup_index = DedupIndex::new();
        #[cfg(feature = "quorum-write")]
        let mut quorum_store = None;
        let compression_policy = ContentCompressionPolicy::off();

        let first_redirect = encode_chunk_with_dedup(
            true,
            &mut store,
            &record,
            0,
            &payload,
            &mut dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            &compression_policy,
        )
        .expect("first canonical write should encode redirect");
        assert!(is_dedup_redirect(&first_redirect));
        let canonical_key =
            decode_dedup_redirect(&first_redirect).expect("first redirect should decode");
        assert!(store.contains_key(canonical_key));

        let fingerprint = crate::encoding::compute_content_fingerprint(&payload);
        let hash = fingerprint.as_dedup_hash();
        assert_eq!(dedup_index.lookup_hash(&hash), Some(canonical_key));
        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(&store, &fingerprint)
                .expect("refcount read should succeed"),
            1
        );

        let duplicate_redirect = encode_chunk_with_dedup(
            true,
            &mut store,
            &record,
            1,
            &payload,
            &mut dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            &compression_policy,
        )
        .expect("duplicate write should encode redirect");

        assert_eq!(
            decode_dedup_redirect(&duplicate_redirect).expect("duplicate redirect should decode"),
            canonical_key
        );
        let stats = dedup_index.stats();
        assert_eq!(stats.dedup_hits, 1);
        assert_eq!(stats.dedup_bytes_saved, u64::from(content_chunk_size()));
        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(&store, &fingerprint)
                .expect("refcount read should succeed"),
            2
        );
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn inline_dedup_canonical_probe_uses_write_store_route() {
        let payload = vec![0x6b; content_chunk_size() as usize];
        let record = test_record(3, 1, payload.len() as u64);
        let fingerprint = crate::encoding::compute_content_fingerprint(&payload);
        let canonical_key = crate::object_keys::content_dedup_object_key(&fingerprint);
        let canonical =
            encode_content_chunk(&record, 0, &payload, &ContentCompressionPolicy::off())
                .expect("encode canonical chunk");
        let mut routed = BTreeMap::new();
        routed.insert(canonical_key, canonical);
        let mut store = RoutedReadStore {
            raw: temp_store("routed-dedup-probe-empty-raw"),
            routed,
            read_error_key: None,
        };
        crate::dedup_refcount::DedupRefCount::init(&mut store.raw, &fingerprint)
            .expect("seed canonical refcount metadata");
        let mut dedup_index = DedupIndex::new();
        #[cfg(feature = "quorum-write")]
        let mut quorum_store = None;

        let redirect = encode_chunk_with_dedup(
            true,
            &mut store,
            &record,
            0,
            &payload,
            &mut dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            &ContentCompressionPolicy::off(),
        )
        .expect("canonical probe should use the routed read authority");

        assert_eq!(
            decode_dedup_redirect(&redirect).expect("dedup redirect should decode"),
            canonical_key
        );
        assert!(
            !store.raw.contains_key(canonical_key),
            "routed canonical probe must not populate or depend on the raw store"
        );
        assert_eq!(
            dedup_index.lookup_hash(&fingerprint.as_dedup_hash()),
            Some(canonical_key)
        );
        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(&store.raw, &fingerprint)
                .expect("read routed canonical refcount"),
            2
        );
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn pool_backed_dedup_rejects_substituted_canonical_payload() {
        let mut pool = temp_pool("dedup-substituted-canonical");
        let desired = vec![0x5c; content_chunk_size() as usize];
        let substituted = vec![0x6d; desired.len()];
        let record = test_record(4, 3, desired.len() as u64);
        let fingerprint = crate::encoding::compute_content_fingerprint(&desired);
        let canonical_key = content_dedup_object_key(&fingerprint);
        let substituted_bytes =
            encode_content_chunk(&record, 0, &substituted, &ContentCompressionPolicy::off())
                .expect("encode substituted canonical chunk");
        pool.put_with_receipt(DeviceIoClass::Data, canonical_key, &substituted_bytes)
            .expect("publish substituted canonical payload");

        let mut store = pool.primary_store_mut();
        let mut dedup_index = DedupIndex::new();
        #[cfg(feature = "quorum-write")]
        let mut quorum_store = None;
        let error = encode_chunk_with_dedup(
            true,
            &mut store,
            &record,
            0,
            &desired,
            &mut dedup_index,
            #[cfg(feature = "quorum-write")]
            &mut quorum_store,
            &ContentCompressionPolicy::off(),
        )
        .expect_err("substituted canonical payload must not authorize a redirect");

        assert!(matches!(
            error,
            FileSystemError::CorruptState {
                reason: "dedup canonical payload does not match its content-addressed key"
            }
        ));
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn dedup_canonical_read_errors_propagate_through_write_store() {
        let payload = b"dedup canonical read failure".to_vec();
        let record = test_record(4, 2, payload.len() as u64);
        let fingerprint = crate::encoding::compute_content_fingerprint(&payload);
        let canonical_key = crate::object_keys::content_dedup_object_key(&fingerprint);
        let redirect = crate::encoding::encode_dedup_redirect(canonical_key);
        let redirect_key =
            content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let mut raw = temp_store("routed-dedup-read-error");
        raw.put(redirect_key, &redirect)
            .expect("write per-inode dedup redirect");
        let store = RoutedReadStore {
            raw,
            routed: BTreeMap::new(),
            read_error_key: Some(canonical_key),
        };
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: payload.len() as u32,
            checksum: checksum64(&redirect),
            placement_receipt_generation: 0,
            small_map_birth: None,
        };

        let err = read_content_chunk_from_write_store(&store, record.inode_id, &chunk_ref)
            .expect_err("canonical route failure must not become content corruption");

        assert!(matches!(
            err,
            FileSystemError::CorruptState {
                reason: "routed canonical read failure"
            }
        ));
    }

    #[test]
    fn raw_chunk_publication_checks_the_full_reference_and_current_birth() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut pool = Pool::create(
            PoolConfig {
                name: "chunk-publication".into(),
                root_path: root.path().join("pool"),
                devices: vec![DeviceConfig {
                    media_class: Default::default(),
                    path: member.clone(),
                    backing: DeviceBacking::RegularFileDev,
                    class: DeviceClass::Data,
                    kind: DeviceKind::Block { path: member },
                    encryption: None,
                    compression: None,
                }],
            },
            PoolProperties::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        let bytes = b"unchanged payload carried into the next filesystem root";
        let record = test_record(5, 7, bytes.len() as u64);
        let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let encoded = encode_content_chunk(&record, 0, bytes, &ContentCompressionPolicy::off()).unwrap();
        let place = |pool: &mut Pool, key, payload: &[u8]| {
            pool.put_with_receipt(DeviceIoClass::Data, key, payload)
                .unwrap()
                .1
                .generation
        };
        let mut reference = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: bytes.len() as u32,
            checksum: checksum64(&encoded),
            placement_receipt_generation: place(&mut pool, key, &encoded),
            small_map_birth: None,
        };
        let mut evidence = PublicationChunkEvidence::default();
        let verify = |pool: &Pool, evidence: &mut PublicationChunkEvidence, reference: &ContentChunkRef, retained| {
            evidence.verify(&MountedContentReadAuthority::new(pool), record.inode_id, reference, retained)
        };
        verify(&pool, &mut evidence, &reference, false).unwrap();
        assert_eq!(evidence.verified.len(), 1);
        verify(&pool, &mut evidence, &reference, true).unwrap();
        let mut wrong_len = reference.clone();
        wrong_len.len += 1;
        assert!(verify(&pool, &mut evidence, &wrong_len, true).is_err());

        let previous = reference.placement_receipt_generation;
        let replacement = place(&mut pool, key, &encoded);
        assert!(replacement > previous);
        assert!(matches!(
            verify(&pool, &mut evidence, &reference, true),
            Err(FileSystemError::ReceiptAuthorityStale { expected_generation, observed_generation, .. })
                if expected_generation == previous && observed_generation == replacement
        ));
        reference.placement_receipt_generation = replacement;
        verify(&pool, &mut evidence, &reference, true).unwrap();

        let canonical = content_dedup_object_key(&crate::encoding::compute_content_fingerprint(bytes));
        place(&mut pool, canonical, &encoded);
        let redirect = crate::encoding::encode_dedup_redirect(canonical);
        reference.checksum = checksum64(&redirect);
        reference.placement_receipt_generation = place(&mut pool, key, &redirect);
        verify(&pool, &mut evidence, &reference, true).unwrap();
        place(&mut pool, canonical, b"wrong current canonical bytes");
        assert!(verify(&pool, &mut evidence, &reference, true).is_err());
    }

    #[test]
    fn sealed_raw_patch_proves_only_the_current_plain_chunk() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut pool = Pool::create(
            PoolConfig {
                name: "sealed-chunk".into(),
                root_path: root.path().join("pool"),
                devices: vec![DeviceConfig {
                    media_class: Default::default(),
                    path: member.clone(),
                    backing: DeviceBacking::RegularFileDev,
                    class: DeviceClass::Data,
                    kind: DeviceKind::Block { path: member },
                    encryption: None,
                    compression: None,
                }],
            }, PoolProperties::default(), &StoreOptions::default(),
        ).unwrap();
        let payload = b"exact new chunk";
        let record = test_record(5, 7, payload.len() as u64);
        let plain = encode_content_chunk(&record, 0, payload, &ContentCompressionPolicy::off()).unwrap();
        let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let publish = |pool: &mut Pool, record: &InodeRecord, bytes: Vec<u8>, advertised_len| {
            let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
            publish_sparse_patch_batch(
                content_chunk_size(),
                &mut DedupIndex::new(), &mut pool.pool_store_mut(), record, BTreeMap::new(),
                vec![PreparedChunk { key, encoded: bytes, index: 0, len: advertised_len }],
                #[cfg(feature = "quorum-write")]
                None,
            ).unwrap()
        };
        let mut result = publish(&mut pool, &record, plain.clone(), payload.len() as u32);
        assert_eq!(result.checked_batch_chunks.len(), 1);
        let reference = result.checked_batch_chunks[0].1.clone();
        let mut evidence = PublicationChunkEvidence::default();
        let reader = MountedContentReadAuthority::new(&pool);
        evidence.record_checked_batch(&mut result);
        assert_eq!(evidence.sealed.len(), 1);
        evidence.verify(&reader, record.inode_id, &reference, false).unwrap();
        assert!(evidence.sealed.is_empty());
        assert_eq!(evidence.verified.len(), 1);

        let mut wrong_len = reference.clone();
        wrong_len.len += 1;
        let mut checked_again = publish(&mut pool, &record, plain.clone(), payload.len() as u32);
        evidence.record_checked_batch(&mut checked_again);
        assert!(evidence.verify(&MountedContentReadAuthority::new(&pool), record.inode_id, &wrong_len, false).is_err());

        let mut checked_again = publish(&mut pool, &record, plain.clone(), payload.len() as u32);
        let next = pool.put_with_receipt(DeviceIoClass::Data, key, &plain).unwrap().1;
        evidence.record_checked_batch(&mut checked_again);
        assert!(matches!(evidence.verify(&MountedContentReadAuthority::new(&pool), record.inode_id, &reference, false),
            Err(FileSystemError::ReceiptAuthorityStale { observed_generation, .. }) if observed_generation == next.generation));

        let next_record = test_record(5, 8, payload.len() as u64);
        let encoded_for_other_version = publish(&mut pool, &next_record, plain, payload.len() as u32);
        assert!(encoded_for_other_version.checked_batch_chunks.is_empty());
        let redirected_record = test_record(5, 9, payload.len() as u64);
        let redirect = crate::encoding::encode_dedup_redirect(ObjectKey::from_name(b"canonical"));
        assert!(publish(&mut pool, &redirected_record, redirect, payload.len() as u32).checked_batch_chunks.is_empty());
    }

    #[test]
    fn pool_backed_mutation_read_rejects_superseded_chunk_receipt() {
        let mut pool = temp_pool("mutation-stale-receipt");
        let payload = b"receipt-bound mutation source";
        let record = test_record(5, 7, payload.len() as u64);
        let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let encoded = encode_content_chunk(&record, 0, payload, &Default::default())
            .expect("encode receipt fixture chunk");
        let (_, original_receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("write original chunk");
        let (_, replacement_receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("rewrite identical chunk under replacement receipt");
        assert!(replacement_receipt.generation > original_receipt.generation);
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: payload.len() as u32,
            checksum: checksum64(&encoded),
            placement_receipt_generation: original_receipt.generation,
            small_map_birth: None,
        };
        let store = pool.primary_store_mut();

        let error = read_content_chunk_from_write_store(&store, record.inode_id, &chunk_ref)
            .expect_err("mounted mutation must reject superseded receipt authority");

        assert!(matches!(
            error,
            FileSystemError::ReceiptAuthorityStale {
                expected_generation,
                observed_generation,
                ..
            } if expected_generation == original_receipt.generation
                && observed_generation == replacement_receipt.generation
        ));
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn pool_backed_dedup_reflink_rejects_superseded_source_receipt() {
        let mut pool = temp_pool("dedup-reflink-stale-source-receipt");
        let payload = vec![0x7e; content_chunk_size() as usize];
        let source = test_record(6, 8, payload.len() as u64);
        let destination = test_record(7, 9, payload.len() as u64);
        let source_chunk_key =
            content_chunk_object_key_for_version(source.inode_id, source.data_version, 0);
        let source_chunk =
            encode_content_chunk(&source, 0, &payload, &ContentCompressionPolicy::off())
                .expect("encode reflink source chunk");
        let (_, original_receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, source_chunk_key, &source_chunk)
            .expect("write source chunk");
        let source_manifest = ContentManifestObject {
            inode_id: source.inode_id,
            data_version: source.data_version,
            file_size: source.size,
            chunk_size: content_chunk_size(),
            chunks: vec![ContentChunkRef {
                chunk_index: 0,
                data_version: source.data_version,
                len: payload.len() as u32,
                checksum: checksum64(&source_chunk),
                placement_receipt_generation: original_receipt.generation,
                small_map_birth: None,
            }],
        };
        pool.put_with_receipt(
            DeviceIoClass::Data,
            content_object_key_for_version(source.inode_id, source.data_version),
            &encode_content_manifest(&source_manifest),
        )
        .expect("write source manifest");
        let (_, replacement_receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, source_chunk_key, &source_chunk)
            .expect("supersede source chunk receipt");
        assert!(replacement_receipt.generation > original_receipt.generation);

        let mut dedup_index = DedupIndex::new();
        let mut store = pool.primary_store_mut();
        let layout = read_content_layout_from_write_store(&store, source.inode_id, &source)
            .expect("verify source layout for reflink admission");
        let error = reflink_chunked_content(
            true,
            &mut store,
            &source,
            layout,
            &destination,
            &mut dedup_index,
            &ContentCompressionPolicy::off(),
        )
        .expect_err("dedup reflink must reject superseded source authority");

        assert!(matches!(
            error,
            FileSystemError::ReceiptAuthorityStale {
                expected_generation,
                observed_generation,
                ..
            } if expected_generation == original_receipt.generation
                && observed_generation == replacement_receipt.generation
        ));
    }

    #[test]
    fn mounted_content_scrub_authority_reads_inline_plaintext_and_evidence() {
        let mut store = temp_store("mounted-inline-authority");
        let payload = b"inline plaintext".to_vec();
        let record = test_record(7, 3, payload.len() as u64);
        let key = content_object_key_for_version(record.inode_id, record.data_version);
        let encoded = encode_content(&record, &payload);
        store.put(key, &encoded).expect("write inline");

        let read = read_mounted_content_scrub_block(
            &store,
            record.inode_id,
            &record,
            MountedContentScrubReadTarget::Inline,
            None,
        )
        .expect("authority read");

        assert_eq!(
            read.block_id,
            ScrubBlockId {
                inode_id: record.inode_id.get(),
                data_version: record.data_version,
                kind: ScrubBlockKind::InlineContent,
            }
        );
        assert_eq!(read.object_key, Some(key));
        assert_eq!(read.plaintext_bytes, payload);
        assert_eq!(
            read.checksum_evidence.layer,
            MountedContentChecksumLayer::InlineContentBody
        );
        assert!(read.checksum_evidence.matches_expected());
        assert_eq!(
            read.placement_evidence,
            MountedContentPlacementEvidence::ReceiptMissing {
                expected_generation: None,
            }
        );
    }

    #[test]
    fn mounted_content_scrub_authority_reads_inline_through_pool_when_available() {
        let raw_store = temp_store("mounted-inline-pool-empty-raw");
        let mut pool = temp_pool("mounted-inline-pool-authority");
        let payload = b"inline pool plaintext".to_vec();
        let record = test_record(7, 4, payload.len() as u64);
        let key = content_object_key_for_version(record.inode_id, record.data_version);
        let encoded = encode_content(&record, &payload);
        let (_, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("write inline through pool");

        let read = read_mounted_content_scrub_block(
            &raw_store,
            record.inode_id,
            &record,
            MountedContentScrubReadTarget::Inline,
            Some(&pool),
        )
        .expect("authority read through pool");

        assert_eq!(read.object_key, Some(key));
        assert_eq!(read.plaintext_bytes, payload);
        assert!(read.checksum_evidence.matches_expected());
        assert_eq!(
            read.placement_evidence,
            MountedContentPlacementEvidence::ReceiptObservedButUnbound {
                generation: receipt.generation,
            }
        );
    }

    #[test]
    fn member_chunk_checks_manifest_against_verified_frame_checksum() {
        let payload = vec![3; 128 * 1024];
        let record = test_record(9, 4, payload.len() as u64);
        let encoded = encode_content_chunk(&record, 0, &payload, &ContentCompressionPolicy::off()).unwrap();
        let verified = checksum64(&encoded);
        let row = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: payload.len() as u32,
            checksum: verified,
            placement_receipt_generation: 1,
            small_map_birth: None,
        };
        let read = |row: &ContentChunkRef| decode_plain_member_chunk(record.inode_id, row, &encoded, verified);
        let plain = read(&row).unwrap();
        assert_eq!(plain, payload);
        assert_eq!(plain.as_ptr(), encoded[encoded.len() - payload.len()..].as_ptr());
        let bad = |raw: &[u8]| decode_plain_member_chunk(record.inode_id, &row, raw, checksum64(raw)).is_none();
        assert!(bad(&encoded[..encoded.len() - 1]));
        assert!(read(&ContentChunkRef { chunk_index: 1, ..row }).is_none());
        assert!(decode_plain_member_chunk(InodeId::new(10), &row, &encoded, verified).is_none());
        assert!(read(&ContentChunkRef { checksum: checksum64(b"other frame"), ..row }).is_none());
        assert!(read(&ContentChunkRef { data_version: row.data_version + 1, ..row }).is_none());
        assert!(read(&ContentChunkRef { len: row.len - 1, ..row }).is_none());

        let len = row.len;
        let manifest = ContentManifestObject {
            inode_id: record.inode_id,
            data_version: record.data_version,
            file_size: u64::from(len) * 2,
            chunk_size: len,
            chunks: vec![row, ContentChunkRef::hole(1, len)],
        };
        let assembled = read_manifest_bytes_range(&manifest, u64::from(len) - 2, 4, |inode, row| {
            let raw = encoded.clone();
            let plain = decode_plain_member_chunk(inode, row, &raw, verified).unwrap();
            let start = raw.len() - plain.len();
            Ok(MemberChunkBytes { raw, start })
        }).unwrap();
        assert_eq!(assembled, [3, 3, 0, 0]);
    }

    #[test]
    fn mounted_content_scrub_authority_reads_chunk_plaintext_and_checksum_layer() {
        let mut store = temp_store("mounted-chunk-authority");
        let payload = b"chunk plaintext authority".to_vec();
        let record = test_record(9, 4, payload.len() as u64);
        let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let encoded = encode_content_chunk(&record, 0, &payload, &ContentCompressionPolicy::off())
            .expect("encode mounted scrub chunk");
        let checksum = checksum64(&encoded);
        store.put(key, &encoded).expect("write chunk");
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: payload.len() as u32,
            checksum,
            placement_receipt_generation: 0,
            small_map_birth: None,
        };

        let read = read_mounted_content_scrub_block(
            &store,
            record.inode_id,
            &record,
            MountedContentScrubReadTarget::ContentChunk(&chunk_ref),
            None,
        )
        .expect("authority read");

        assert_eq!(
            read.block_id,
            ScrubBlockId {
                inode_id: record.inode_id.get(),
                data_version: record.data_version,
                kind: ScrubBlockKind::ContentChunk { chunk_index: 0 },
            }
        );
        assert_eq!(read.object_key, Some(key));
        assert_eq!(read.plaintext_bytes, payload);
        assert_eq!(
            read.checksum_evidence,
            MountedContentChecksumEvidence {
                layer: MountedContentChecksumLayer::EncodedContentChunk,
                expected: Some(checksum),
                actual: checksum,
                encoded_len: encoded.len() as u64,
            }
        );
        assert_eq!(
            read.placement_evidence,
            MountedContentPlacementEvidence::ReceiptMissing {
                expected_generation: None,
            }
        );
    }

    #[test]
    fn mounted_content_scrub_authority_reads_chunk_through_pool_when_available() {
        let raw_store = temp_store("mounted-chunk-pool-empty-raw");
        let mut pool = temp_pool("mounted-chunk-pool-authority");
        let payload = b"chunk pool plaintext authority".to_vec();
        let record = test_record(9, 5, payload.len() as u64);
        let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let encoded = encode_content_chunk(&record, 0, &payload, &ContentCompressionPolicy::off())
            .expect("encode pool scrub chunk");
        let checksum = checksum64(&encoded);
        let (_, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("write chunk through pool");
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: payload.len() as u32,
            checksum,
            placement_receipt_generation: receipt.generation,
            small_map_birth: None,
        };

        let read = read_mounted_content_scrub_block(
            &raw_store,
            record.inode_id,
            &record,
            MountedContentScrubReadTarget::ContentChunk(&chunk_ref),
            Some(&pool),
        )
        .expect("authority read through pool");

        assert_eq!(read.object_key, Some(key));
        assert_eq!(read.plaintext_bytes, payload);
        assert_eq!(
            read.checksum_evidence,
            MountedContentChecksumEvidence {
                layer: MountedContentChecksumLayer::EncodedContentChunk,
                expected: Some(checksum),
                actual: checksum,
                encoded_len: encoded.len() as u64,
            }
        );
        #[cfg(feature = "distributed-repair")]
        {
            assert!(matches!(
                read.placement_evidence,
                MountedContentPlacementEvidence::ReceiptVerified {
                    generation,
                    ..
                } if generation == receipt.generation
            ));
            assert!(read.placement_evidence.allows_repair_dispatch());
        }
        #[cfg(not(feature = "distributed-repair"))]
        assert_eq!(
            read.placement_evidence,
            MountedContentPlacementEvidence::ReceiptObservedButUnbound {
                generation: receipt.generation,
            }
        );
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn mounted_content_scrub_authority_resolves_dedup_canonical_through_pool() {
        let raw_store = temp_store("mounted-dedup-pool-empty-raw");
        let mut pool = temp_pool("mounted-dedup-pool-authority");
        let payload = b"canonical pool plaintext authority".to_vec();
        let record = test_record(15, 8, payload.len() as u64);
        let canonical_record = test_record(16, 3, payload.len() as u64);
        let fingerprint = crate::encoding::compute_content_fingerprint(&payload);
        let canonical_key = crate::object_keys::content_dedup_object_key(&fingerprint);
        let canonical_encoded = encode_content_chunk(
            &canonical_record,
            0,
            &payload,
            &ContentCompressionPolicy::off(),
        )
        .expect("encode dedup canonical chunk");
        pool.put_with_receipt(DeviceIoClass::Data, canonical_key, &canonical_encoded)
            .expect("write canonical chunk through pool");

        let redirect_key =
            content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let redirect = crate::encoding::encode_dedup_redirect(canonical_key);
        let checksum = checksum64(&redirect);
        let (_, redirect_receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, redirect_key, &redirect)
            .expect("write dedup redirect through pool");
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: payload.len() as u32,
            checksum,
            placement_receipt_generation: redirect_receipt.generation,
            small_map_birth: None,
        };

        let read = read_mounted_content_scrub_block(
            &raw_store,
            record.inode_id,
            &record,
            MountedContentScrubReadTarget::ContentChunk(&chunk_ref),
            Some(&pool),
        )
        .expect("dedup canonical read through pool");

        assert_eq!(read.object_key, Some(redirect_key));
        assert_eq!(read.plaintext_bytes, payload);
        assert_eq!(read.checksum_evidence.expected, Some(checksum));
        assert!(read.checksum_evidence.matches_expected());
        #[cfg(feature = "distributed-repair")]
        assert!(matches!(
            read.placement_evidence,
            MountedContentPlacementEvidence::ReceiptVerified {
                generation,
                ..
            } if generation == redirect_receipt.generation
        ));
        #[cfg(not(feature = "distributed-repair"))]
        assert_eq!(
            read.placement_evidence,
            MountedContentPlacementEvidence::ReceiptObservedButUnbound {
                generation: redirect_receipt.generation,
            }
        );
    }

    #[test]
    fn mounted_content_scrub_authority_accepts_manifest_retained_chunk_version() {
        let mut store = temp_store("mounted-retained-chunk-version");
        let payload = b"retained chunk reference".to_vec();
        let chunk_record = test_record(13, 6, payload.len() as u64);
        let current_record = test_record(13, 7, payload.len() as u64);
        let key = content_chunk_object_key_for_version(
            chunk_record.inode_id,
            chunk_record.data_version,
            0,
        );
        let encoded =
            encode_content_chunk(&chunk_record, 0, &payload, &ContentCompressionPolicy::off())
                .expect("encode retained chunk");
        let checksum = checksum64(&encoded);
        store.put(key, &encoded).expect("write retained chunk");
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: chunk_record.data_version,
            len: payload.len() as u32,
            checksum,
            placement_receipt_generation: 0,
            small_map_birth: None,
        };
        let manifest = ContentManifestObject {
            inode_id: current_record.inode_id,
            data_version: current_record.data_version,
            file_size: current_record.size,
            chunk_size: content_chunk_size(),
            chunks: vec![chunk_ref.clone()],
        };
        validate_content_manifest(current_record.inode_id, &current_record, &manifest)
            .expect("current manifest may retain an unchanged older chunk version");

        let read = read_mounted_content_scrub_block(
            &store,
            current_record.inode_id,
            &current_record,
            MountedContentScrubReadTarget::ContentChunk(&chunk_ref),
            None,
        )
        .expect("scrub must follow the chunk identity bound by the current manifest");

        assert_eq!(read.object_key, Some(key));
        assert_eq!(read.plaintext_bytes, payload);
        assert_eq!(read.block_id.data_version, chunk_record.data_version);
        assert!(read.checksum_evidence.matches_expected());
    }

    #[test]
    fn mounted_content_scrub_authority_rejects_stale_chunk_receipt() {
        let mut pool = temp_pool("mounted-stale-receipt");
        let payload = b"receipt-stale chunk".to_vec();
        let record = test_record(11, 5, payload.len() as u64);
        let key = content_chunk_object_key_for_version(record.inode_id, record.data_version, 0);
        let encoded = encode_content_chunk(&record, 0, &payload, &ContentCompressionPolicy::off())
            .expect("encode stale-receipt chunk");
        let checksum = checksum64(&encoded);
        let (_, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("write through pool");
        let expected_generation = receipt.generation.saturating_add(1);
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: record.data_version,
            len: payload.len() as u32,
            checksum,
            placement_receipt_generation: expected_generation,
            small_map_birth: None,
        };

        let error = read_mounted_content_scrub_block(
            pool.raw_primary_store(),
            record.inode_id,
            &record,
            MountedContentScrubReadTarget::ContentChunk(&chunk_ref),
            Some(&pool),
        )
        .expect_err("stale receipt authority must fail closed");

        assert!(matches!(
            error,
            FileSystemError::ReceiptAuthorityStale {
                expected_generation,
                observed_generation,
                ..
            } if expected_generation == receipt.generation.saturating_add(1)
                && observed_generation == receipt.generation
        ));
    }

    #[test]
    fn manifest_range_clips_both_frames_and_preserves_explicit_and_implicit_holes() {
        let inode = InodeId::new(1);
        let row = |chunk_index| ContentChunkRef {
            chunk_index,
            data_version: 1,
            len: 512,
            checksum: IntegrityDigest64(1),
            placement_receipt_generation: 1,
            small_map_birth: None,
        };
        let manifest = ContentManifestObject {
            inode_id: inode,
            data_version: 1,
            file_size: 6 * 512,
            chunk_size: 512,
            chunks: vec![row(0), row(1), ContentChunkRef::hole(2, 512), row(4), row(5)],
        };
        let mut visited = Vec::new();
        let bytes = read_manifest_range(&manifest, 2 * 512 - 3, 3 + 1024 + 5, |id, frame| {
            visited.push(frame.chunk_index);
            let bytes = (0..512).map(|pos| (pos % 251) as u8).collect();
            Ok(ContentChunkObject {
                inode_id: id,
                chunk_index: frame.chunk_index,
                data_version: frame.data_version,
                bytes,
            })
        }).unwrap();
        assert_eq!(visited, [1, 4]);
        assert_eq!(&bytes[..3], &[7, 8, 9]);
        assert_eq!(&bytes[3..1027], &[0; 1024]);
        assert_eq!(&bytes[1027..], &[0, 1, 2, 3, 4]);
        let result = read_manifest_range(&manifest, 3 * 512, 513, |_, _| {
            Err(FileSystemError::CorruptState { reason: "unreadable named frame" })
        });
        assert!(matches!(result, Err(FileSystemError::CorruptState { reason: "unreadable named frame" })));
    }

    #[test]
    fn sparse_range_read_from_hole_ref_only_materializes_requested_bytes() {
        let store = temp_store("hole-ref-range");
        let layout = ContentLayout::Chunked(ContentManifestObject {
            inode_id: InodeId::new(1),
            data_version: 1,
            file_size: u32::MAX as u64,
            chunk_size: u32::MAX,
            chunks: vec![ContentChunkRef::hole(0, u32::MAX)],
        });

        let bytes = read_content_range_from_layout(&store, &layout, u32::MAX as u64 - 1, 1, None)
            .expect("read tail byte from sparse hole ref");

        assert_eq!(bytes, vec![0]);
    }

    #[test]
    fn sparse_range_read_from_missing_chunk_only_materializes_requested_bytes() {
        let store = temp_store("missing-hole-range");
        let layout = ContentLayout::Chunked(ContentManifestObject {
            inode_id: InodeId::new(2),
            data_version: 1,
            file_size: u32::MAX as u64,
            chunk_size: u32::MAX,
            chunks: Vec::new(),
        });

        let bytes = read_content_range_from_layout(&store, &layout, u32::MAX as u64 - 1, 1, None)
            .expect("read tail byte from implicit sparse chunk");

        assert_eq!(bytes, vec![0]);
    }

    #[test]
    fn sparse_overlay_reads_existing_bytes_through_write_store_route() {
        let payload = b"old routed sparse content".to_vec();
        let old_record = test_record(77, 1, payload.len() as u64);
        let new_record = test_record(77, 2, payload.len() as u64);
        let encoded =
            encode_content_chunk(&old_record, 0, &payload, &ContentCompressionPolicy::off())
                .expect("encode sparse source chunk");
        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: old_record.data_version,
            len: payload.len() as u32,
            checksum: checksum64(&encoded),
            placement_receipt_generation: 0,
            small_map_birth: None,
        };
        let manifest = ContentManifestObject {
            inode_id: old_record.inode_id,
            data_version: old_record.data_version,
            file_size: old_record.size,
            chunk_size: content_chunk_size(),
            chunks: vec![chunk_ref],
        };
        let old_layout_key =
            content_object_key_for_version(old_record.inode_id, old_record.data_version);
        let old_chunk_key =
            content_chunk_object_key_for_version(old_record.inode_id, old_record.data_version, 0);
        let mut routed = BTreeMap::new();
        routed.insert(old_layout_key, encode_content_manifest_sparse(&manifest));
        routed.insert(old_chunk_key, encoded);
        let mut store = RoutedReadStore {
            raw: temp_store("routed-sparse-overlay-empty-raw"),
            routed,
            read_error_key: None,
        };
        assert!(store
            .raw
            .get(old_layout_key)
            .expect("check raw old layout")
            .is_none());
        assert!(store
            .raw
            .get(old_chunk_key)
            .expect("check raw old chunk")
            .is_none());

        let overlay_offset = 4_u64;
        let overlay = b"pool";
        let mut dedup_index = DedupIndex::new();
        write_chunked_content_with_overlay(WriteChunkedContentOverlay {
            dedup_enabled: false,
            store: &mut store,
            inode_id: old_record.inode_id,
            old_record: &old_record,
            new_record: &new_record,
            overlay_offset,
            overlay_bytes: overlay,
            allow_holes: true,
            confirmed_resize_layout: None,
            resize_tail: None,
            dedup_index: &mut dedup_index,
            #[cfg(feature = "quorum-write")]
            quorum_store: None,
            compression_policy: &ContentCompressionPolicy::off(),
        })
        .expect("rewrite sparse content through routed reads");

        let mut expected = payload;
        expected[overlay_offset as usize..overlay_offset as usize + overlay.len()]
            .copy_from_slice(overlay);
        let rewritten = read_content_from_store(&store.raw, new_record.inode_id, &new_record, None)
            .expect("read rewritten sparse content");
        assert_eq!(rewritten, expected);
    }

    #[test]
    fn sparse_size_changing_overlay_materializes_only_touched_far_chunk() {
        let mut store = temp_store("far-sparse-overlay");
        let old_record = test_record(42, 1, 0);
        let far_chunk_index = 1_000_000_u64;
        let chunk_size = u64::from(content_chunk_size());
        let offset_in_chunk = 123_u64;
        let overlay_offset = far_chunk_index * chunk_size + offset_in_chunk;
        let payload = b"generic-013-fsstress-write".to_vec();
        let new_record = test_record(42, 2, overlay_offset + payload.len() as u64);
        let mut dedup_index = DedupIndex::new();
        let compression_policy = ContentCompressionPolicy::off();

        write_chunked_content_with_overlay(WriteChunkedContentOverlay {
            dedup_enabled: false,
            store: &mut store,
            inode_id: old_record.inode_id,
            old_record: &old_record,
            new_record: &new_record,
            overlay_offset,
            overlay_bytes: &payload,
            allow_holes: true,
            confirmed_resize_layout: None,
            resize_tail: None,
            dedup_index: &mut dedup_index,
            #[cfg(feature = "quorum-write")]
            quorum_store: None,
            compression_policy: &compression_policy,
        })
        .expect("write far sparse overlay");

        let layout = read_content_layout_from_store(&store, new_record.inode_id, &new_record)
            .expect("read new sparse layout");
        let ContentLayout::Chunked(manifest) = &layout else {
            panic!("far sparse overlay must write chunked content");
        };

        assert_eq!(manifest.file_size, new_record.size);
        assert_eq!(manifest.chunks.len(), 1);
        let chunk_ref = &manifest.chunks[0];
        assert_eq!(chunk_ref.chunk_index, far_chunk_index);
        assert_eq!(
            chunk_ref.len,
            (offset_in_chunk + payload.len() as u64) as u32
        );
        assert!(!chunk_ref.is_hole());

        let prefix =
            read_content_range_from_layout(&store, &layout, far_chunk_index * chunk_size, 8, None)
                .expect("read sparse prefix in touched chunk");
        assert_eq!(prefix, vec![0_u8; 8]);
        let read_back =
            read_content_range_from_layout(&store, &layout, overlay_offset, payload.len(), None)
                .expect("read far sparse overlay bytes");
        assert_eq!(read_back, payload);
    }

    /// `read_chunk_bytes_with_receipt` falls back to the raw store when
    /// the chunk ref carries receipt generation zero (receiptless path).
    #[test]
    fn receiptless_chunk_reads_via_raw_store() {
        let mut store = temp_store("receiptless-raw");
        let key = ObjectKey::from_name([1; 32]);
        let payload = b"receiptless test payload".to_vec();
        store.put(key, &payload).expect("write chunk");

        let chunk_ref = ContentChunkRef {
            data_version: 1,
            chunk_index: 0,
            len: payload.len() as u32,
            checksum: IntegrityDigest64(0),
            placement_receipt_generation: 0,
            small_map_birth: None,
        };

        let result = read_chunk_bytes_with_receipt(&store, None, &chunk_ref, key)
            .expect("read receiptless chunk bytes");
        assert_eq!(result, payload);
    }

    /// `read_chunk_bytes_with_receipt` skips the pool path when no pool is
    /// available, even for a non-zero receipt generation.
    #[test]
    fn receipted_chunk_reads_via_raw_store_when_pool_is_none() {
        let mut store = temp_store("receipted-no-pool");
        let key = ObjectKey::from_name([2; 32]);
        let payload = b"receipted but no pool".to_vec();
        store.put(key, &payload).expect("write chunk");

        let chunk_ref = ContentChunkRef {
            data_version: 1,
            chunk_index: 0,
            len: payload.len() as u32,
            checksum: IntegrityDigest64(0),
            placement_receipt_generation: 42, // non-zero, but pool is None
            small_map_birth: None,
        };

        let result = read_chunk_bytes_with_receipt(&store, None, &chunk_ref, key)
            .expect("read receipted chunk without pool");
        assert_eq!(result, payload);
    }

    /// `read_content_chunk_from_store` with a hole ref must synthesize zeros
    /// and never touch the pool or store.
    #[test]
    fn hole_chunk_synthesizes_zeros() {
        let store = temp_store("hole-zeros");
        let hole_ref = ContentChunkRef::hole(0, 128);

        let result = read_content_chunk_from_store(&store, InodeId::new(30), &hole_ref, None)
            .expect("read hole chunk");
        assert_eq!(result.bytes, vec![0u8; 128]);
    }
}

#[cfg(test)]
mod receipt_readback_authority_tests {
    use super::*;
    use crate::ack_receipt::{classify_read_receipt, ReadReceiptEvidence};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_local_object_store::pool::{Pool, PoolConfig, PoolProperties};
    use tidefs_local_object_store::{
        DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass, DeviceKind, StoreOptions,
    };

    fn temp_store(label: &str) -> LocalObjectStore {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-rdbk-auth-raw-{label}-{nanos}-{}",
            std::process::id()
        ));
        LocalObjectStore::open(root).expect("open temp object store")
    }

    fn temp_pool(label: &str) -> Pool {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-rdbk-auth-{label}-{nanos}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        let config = PoolConfig {
            name: "testpool".into(),
            root_path: root.clone(),
            devices: vec![DeviceConfig {
                media_class: Default::default(),
                path: data_dir.clone(),
                backing: DeviceBacking::DirectoryObjectStoreCompat,
                class: DeviceClass::Data,
                kind: DeviceKind::Single { path: data_dir },
                encryption: None,
                compression: None,
            }],
        };
        Pool::create(
            config,
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .expect("create temp pool")
    }

    /// Valid receipt: generation matches and receipt is committed authority.
    /// Read should succeed through pool's receipt-verified path.
    #[test]
    fn valid_receipt_reads_through_pool() {
        let mut pool = temp_pool("valid-rdbk");
        let key = tidefs_local_object_store::ObjectKey::from_name(b"chunk-valid");
        let payload = b"receipt-validated read payload";

        let (_stored, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, payload)
            .expect("put_with_receipt");

        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: 1,
            len: payload.len() as u32,
            checksum: IntegrityDigest64(0),
            placement_receipt_generation: receipt.generation,
            small_map_birth: None,
        };

        let result =
            read_chunk_bytes_with_receipt(pool.raw_primary_store(), Some(&pool), &chunk_ref, key)
                .expect("valid receipt should read through pool");
        assert_eq!(result, payload);
    }

    /// Receiptless chunk refs should still route through the pool when a pool
    /// is available, using the pool's no-receipt read behavior.
    #[test]
    fn receiptless_chunk_reads_through_pool_when_available() {
        let raw_store = temp_store("receiptless-pool-empty-raw");
        let mut pool = temp_pool("receiptless-pool-rdbk");
        let key = tidefs_local_object_store::ObjectKey::from_name(b"chunk-receiptless-pool");
        let payload = b"receiptless pool read payload";

        pool.put(DeviceIoClass::Data, key, payload)
            .expect("pool put");

        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: 1,
            len: payload.len() as u32,
            checksum: IntegrityDigest64(0),
            placement_receipt_generation: 0,
            small_map_birth: None,
        };

        let result = read_chunk_bytes_with_receipt(&raw_store, Some(&pool), &chunk_ref, key)
            .expect("receiptless chunk should read through pool");
        assert_eq!(result, payload);
    }

    /// Missing receipt: chunk ref expects a receipt generation, but pool
    /// has no receipt for that key. Returns ReceiptAuthorityMissing.
    #[test]
    fn missing_receipt_returns_error() {
        let mut pool = temp_pool("missing-rdbk");
        let key = tidefs_local_object_store::ObjectKey::from_name(b"chunk-missing");
        let payload = b"missing receipt payload";

        // Write through raw store (no pool receipt generated).
        {
            let store = pool.raw_primary_store_mut();
            store.put(key, payload).expect("raw put");
        }

        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: 1,
            len: payload.len() as u32,
            checksum: IntegrityDigest64(0),
            placement_receipt_generation: 42,
            small_map_birth: None,
        };

        let result =
            read_chunk_bytes_with_receipt(pool.raw_primary_store(), Some(&pool), &chunk_ref, key);
        match result {
            Err(FileSystemError::ReceiptAuthorityMissing {
                expected_generation: 42,
                ..
            }) => {}
            other => panic!("expected ReceiptAuthorityMissing, got {other:?}"),
        }
    }

    /// Stale receipt: chunk ref expects one generation, pool has a
    /// different (higher) generation from a later rewrite.
    #[test]
    fn stale_receipt_returns_error() {
        let mut pool = temp_pool("stale-rdbk");
        let key = tidefs_local_object_store::ObjectKey::from_name(b"chunk-stale");

        let (_s1, receipt1) = pool
            .put_with_receipt(DeviceIoClass::Data, key, b"first write")
            .expect("put 1");
        let (_s2, receipt2) = pool
            .put_with_receipt(DeviceIoClass::Data, key, b"second write")
            .expect("put 2");

        assert!(receipt2.generation > receipt1.generation);

        let chunk_ref = ContentChunkRef {
            chunk_index: 0,
            data_version: 1,
            len: 11,
            checksum: IntegrityDigest64(0),
            placement_receipt_generation: receipt1.generation,
            small_map_birth: None,
        };

        let result =
            read_chunk_bytes_with_receipt(pool.raw_primary_store(), Some(&pool), &chunk_ref, key);
        match result {
            Err(FileSystemError::ReceiptAuthorityStale {
                expected_generation,
                observed_generation,
                ..
            }) => {
                assert_eq!(expected_generation, receipt1.generation);
                assert_eq!(observed_generation, receipt2.generation);
            }
            other => panic!("expected ReceiptAuthorityStale, got {other:?}"),
        }
    }

    /// classify_read_receipt returns Valid for a well-formed committed receipt.
    #[test]
    fn classify_valid_receipt() {
        let mut pool = temp_pool("classify-valid");
        let key = tidefs_local_object_store::ObjectKey::from_name(b"classify-key");
        let (_stored, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, b"payload")
            .expect("put");

        let evidence = classify_read_receipt(&receipt, receipt.generation);
        assert!(matches!(evidence, ReadReceiptEvidence::Valid { .. }));
        assert!(evidence.is_committed());
    }

    /// classify_read_receipt returns Stale when generations differ.
    #[test]
    fn classify_stale_receipt() {
        let mut pool = temp_pool("classify-stale");
        let key = tidefs_local_object_store::ObjectKey::from_name(b"stale-key");
        let (_stored, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, b"payload")
            .expect("put");

        let evidence = classify_read_receipt(&receipt, receipt.generation + 1);
        assert!(matches!(evidence, ReadReceiptEvidence::Stale { .. }));
        assert!(!evidence.is_committed());
    }

    /// classify_read_receipt returns Synthetic when pool receipt generation is 0.
    #[test]
    fn classify_synthetic_receipt() {
        use tidefs_local_object_store::pool::PlacementReceipt;
        let synthetic = PlacementReceipt {
            object_key: tidefs_local_object_store::ObjectKey::from_name(b"synth"),
            epoch: 0,
            generation: 0,
            policy: Default::default(),
            failure_domain_level: tidefs_durability_layout::FailureDomainLevel::Device,
            payload_len: 0,
            shard_len: 0,
            payload_digest: [0u8; 32],
            targets: vec![],
            planner_replay_receipt: None,
        };

        let evidence = classify_read_receipt(&synthetic, 1);
        assert!(matches!(evidence, ReadReceiptEvidence::Synthetic { .. }));
        assert!(!evidence.is_committed());
        assert_eq!(evidence.label(), "synthetic");
    }

    /// classify_read_receipt reports MalformedPolicy for an ill-formed policy.
    #[test]
    fn classify_malformed_policy_receipt() {
        use tidefs_local_object_store::pool::{PlacementReceipt, PoolRedundancyPolicy};
        let malformed = PlacementReceipt {
            object_key: tidefs_local_object_store::ObjectKey::from_name(b"malformed"),
            epoch: 0,
            generation: 1,
            policy: PoolRedundancyPolicy::Erasure {
                data_shards: 0,
                parity_shards: 1,
            },
            failure_domain_level: tidefs_durability_layout::FailureDomainLevel::Device,
            payload_len: 0,
            shard_len: 0,
            payload_digest: [0u8; 32],
            targets: vec![],
            planner_replay_receipt: None,
        };

        let evidence = classify_read_receipt(&malformed, 1);
        assert!(matches!(
            evidence,
            ReadReceiptEvidence::MalformedPolicy { .. }
        ));
        assert_eq!(evidence.label(), "malformed-policy");
    }

    /// classify_read_receipt reports UnderWidth when target_count < required_width.
    #[test]
    fn classify_under_width_receipt() {
        use tidefs_local_object_store::pool::{PlacementReceipt, PoolRedundancyPolicy};
        let under = PlacementReceipt {
            object_key: tidefs_local_object_store::ObjectKey::from_name(b"under"),
            epoch: 0,
            generation: 1,
            policy: PoolRedundancyPolicy::Replicated { copies: 2 },
            failure_domain_level: tidefs_durability_layout::FailureDomainLevel::Device,
            payload_len: 0,
            shard_len: 0,
            payload_digest: [0u8; 32],
            targets: vec![],
            planner_replay_receipt: None,
        };

        let evidence = classify_read_receipt(&under, 1);
        assert!(matches!(evidence, ReadReceiptEvidence::UnderWidth { .. }));
        assert_eq!(evidence.label(), "under-width");
    }

    /// classify_read_receipt reports OverWidth when target_count > required_width.
    #[test]
    fn classify_over_width_receipt() {
        use tidefs_local_object_store::pool::{
            PlacementReceipt, PlacementReceiptTarget, PoolRedundancyPolicy,
        };
        let over = PlacementReceipt {
            object_key: tidefs_local_object_store::ObjectKey::from_name(b"over"),
            epoch: 0,
            generation: 1,
            policy: PoolRedundancyPolicy::Replicated { copies: 1 },
            failure_domain_level: tidefs_durability_layout::FailureDomainLevel::Device,
            payload_len: 0,
            shard_len: 0,
            payload_digest: [0u8; 32],
            targets: vec![
                PlacementReceiptTarget {
                    device_index: 0,
                    device_guid: [0u8; 16],
                    shard_index: 0,
                    role: tidefs_local_object_store::pool::PlacementTargetRole::Data,
                    stored_digest: [0u8; 32],
                },
                PlacementReceiptTarget {
                    device_index: 1,
                    device_guid: [0u8; 16],
                    shard_index: 0,
                    role: tidefs_local_object_store::pool::PlacementTargetRole::Data,
                    stored_digest: [0u8; 32],
                },
            ],
            planner_replay_receipt: None,
        };

        let evidence = classify_read_receipt(&over, 1);
        assert!(matches!(evidence, ReadReceiptEvidence::OverWidth { .. }));
        assert_eq!(evidence.label(), "over-width");
    }

    /// classify_read_receipt returns Unavailable as a stale variant wrapper.
    #[test]
    fn classify_label_covers_all_variants() {
        // Smoke-test: every variant has a non-empty label.
        let variants = [
            ReadReceiptEvidence::Valid { generation: 1 },
            ReadReceiptEvidence::Unavailable {
                expected_generation: 1,
            },
            ReadReceiptEvidence::Missing {
                expected_generation: 1,
            },
            ReadReceiptEvidence::Stale {
                expected_generation: 1,
                observed_generation: 2,
            },
            ReadReceiptEvidence::Synthetic {
                expected_generation: 1,
                observed_generation: 0,
            },
            ReadReceiptEvidence::MalformedPolicy { generation: 1 },
            ReadReceiptEvidence::UnderWidth {
                generation: 1,
                target_count: 0,
                required_width: 2,
            },
            ReadReceiptEvidence::OverWidth {
                generation: 1,
                target_count: 3,
                required_width: 2,
            },
        ];
        for v in &variants {
            assert!(!v.label().is_empty(), "label empty for {v:?}");
        }
        // Only Valid is committed.
        assert!(variants[0].is_committed());
        for v in &variants[1..] {
            assert!(!v.is_committed(), "{v:?} should not be committed");
        }
    }
}

#[cfg(test)]
mod receipt_durability_tests {
    use super::*;
    use crate::allocation::chunk_receipt_is_durable;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_local_object_store::pool::{Pool, PoolConfig, PoolProperties};
    use tidefs_local_object_store::{
        DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, StoreOptions,
    };

    fn temp_pool(label: &str) -> Pool {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-receipt-rot-{label}-{nanos}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        let config = PoolConfig {
            name: "testpool".into(),
            root_path: root.clone(),
            devices: vec![DeviceConfig {
                media_class: Default::default(),
                path: data_dir.clone(),
                backing: DeviceBacking::DirectoryObjectStoreCompat,
                class: DeviceClass::Data,
                kind: DeviceKind::Single { path: data_dir },
                encryption: None,
                compression: None,
            }],
        };
        Pool::create(
            config,
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .expect("create temp pool")
    }

    #[test]
    fn hole_chunk_ref_is_always_durable() {
        let pool = temp_pool("receipt-hole");
        let hole_ref = ContentChunkRef::hole(0, 4096);
        let key = tidefs_local_object_store::ObjectKey::from_name(b"nonexistent-key");

        assert!(
            chunk_receipt_is_durable(&pool, &hole_ref, key),
            "hole chunk ref must always be durable"
        );
    }
}

#[cfg(test)]
mod rewrite_extent_trimming_tests {
    use super::*;
    use crate::allocation::{
        obsolete_extent_keys_after_receipted_full_replace,
        obsolete_extent_keys_for_chunked_rewrite, obsolete_extent_keys_for_full_replace,
        obsolete_extent_keys_for_inline_replace, queue_extent_keys_for_reclaim,
    };
    use crate::object_keys::{
        content_chunk_object_key_for_version, content_object_key_for_version,
    };
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_local_object_store::pool::{Pool, PoolConfig, PoolProperties};
    use tidefs_local_object_store::{
        DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass, DeviceKind, StoreOptions,
    };
    use tidefs_reclaim_queue_core::BPlusTreeReclaimQueue;
    use tidefs_types_vfs_core::{Generation, NodeKind};

    const TEST_CHUNK_SIZE: u32 = 4096;

    fn temp_pool(label: &str) -> Pool {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "tidefs-trim-{label}-{nanos}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        let config = PoolConfig {
            name: "testpool".into(),
            root_path: root.clone(),
            devices: vec![DeviceConfig {
                media_class: Default::default(),
                path: data_dir.clone(),
                backing: DeviceBacking::DirectoryObjectStoreCompat,
                class: DeviceClass::Data,
                kind: DeviceKind::Single { path: data_dir },
                encryption: None,
                compression: None,
            }],
        };
        Pool::create(
            config,
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .expect("create temp pool")
    }

    fn fixture_record(inode_id: InodeId, data_version: u64, size: u64) -> InodeRecord {
        InodeRecord {
            dir_storage_kind: 0,
            inode_id,
            generation: Generation(1),
            facets: NodeKind::File.to_facets(),
            mode: 0o644,
            uid: 0,
            gid: 0,
            nlink: 1,
            size,
            data_version,
            metadata_version: data_version,
            posix_time: PosixTimeRecord::now(),
            xattr_storage_kind: 0,
            xattrs: BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
            rdev: 0,
        }
    }

    fn encoded_chunk_fixture(
        inode_id: InodeId,
        data_version: u64,
        chunk_index: u64,
        len: u32,
        fill: u8,
    ) -> Vec<u8> {
        let file_size = chunk_index
            .checked_mul(u64::from(TEST_CHUNK_SIZE))
            .and_then(|offset| offset.checked_add(u64::from(len)))
            .expect("fixture size must fit");
        let record = fixture_record(inode_id, data_version, file_size);
        let payload = vec![fill; usize::try_from(len).expect("fixture length must fit")];
        encode_content_chunk(
            &record,
            chunk_index,
            &payload,
            &ContentCompressionPolicy::off(),
        )
        .expect("encode durable chunk fixture")
    }

    /// Build a ContentChunkRef with a durable receipt (via pool put_with_receipt).
    fn durable_chunk_ref(
        pool: &mut Pool,
        inode_id: InodeId,
        data_version: u64,
        chunk_index: u64,
        len: u32,
        fill: u8,
    ) -> (ObjectKey, ContentChunkRef) {
        let encoded = encoded_chunk_fixture(inode_id, data_version, chunk_index, len, fill);
        let key = content_chunk_object_key_for_version(inode_id, data_version, chunk_index);
        let (_, receipt) = pool
            .put_with_receipt(DeviceIoClass::Data, key, &encoded)
            .expect("put_with_receipt");
        let chunk_ref = ContentChunkRef {
            chunk_index,
            data_version,
            len,
            checksum: checksum64(&encoded),
            placement_receipt_generation: receipt.generation,
            small_map_birth: None,
        };
        (key, chunk_ref)
    }

    /// Build a well-formed ContentChunkRef whose encoded object is deliberately
    /// not published, so no matching receipt can exist in the pool.
    fn non_durable_chunk_ref(
        inode_id: InodeId,
        data_version: u64,
        chunk_index: u64,
        len: u32,
        fill: u8,
    ) -> ContentChunkRef {
        let encoded = encoded_chunk_fixture(inode_id, data_version, chunk_index, len, fill);
        ContentChunkRef {
            chunk_index,
            data_version,
            len,
            checksum: checksum64(&encoded),
            placement_receipt_generation: 1, // non-zero but no matching pool receipt
            small_map_birth: None,
        }
    }

    #[test]
    fn obsolete_extent_keys_trimmable_when_replacement_durable() {
        let mut pool = temp_pool("trim-durable");
        let inode_id = InodeId(1);

        // Write old chunks (data_version 1).
        let (old_key0, old_chunk0) =
            durable_chunk_ref(&mut pool, inode_id, 1, 0, TEST_CHUNK_SIZE, 0x10);
        let (old_key1, old_chunk1) =
            durable_chunk_ref(&mut pool, inode_id, 1, 1, TEST_CHUNK_SIZE, 0x11);

        // Write replacement chunks (data_version 2) with durable receipts.
        let (_new_key0, new_chunk0) =
            durable_chunk_ref(&mut pool, inode_id, 2, 0, TEST_CHUNK_SIZE, 0x20);
        let (_new_key1, new_chunk1) =
            durable_chunk_ref(&mut pool, inode_id, 2, 1, TEST_CHUNK_SIZE, 0x21);

        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE) * 2,
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk0, old_chunk1],
        };

        let new_chunks = vec![new_chunk0, new_chunk1];

        let (trimmable, deferred) =
            obsolete_extent_keys_for_chunked_rewrite(&pool, inode_id, &old_manifest, &new_chunks);

        assert_eq!(trimmable.len(), 2, "both old chunks should be trimmable");
        assert!(deferred.is_empty(), "no chunks should be deferred");
        assert!(trimmable.contains(&old_key0));
        assert!(trimmable.contains(&old_key1));
    }

    #[test]
    fn obsolete_extent_keys_deferred_when_replacement_not_durable() {
        let mut pool = temp_pool("trim-deferred");
        let inode_id = InodeId(2);

        // Write old chunks (data_version 1) with durable receipts.
        let (old_key0, old_chunk0) =
            durable_chunk_ref(&mut pool, inode_id, 1, 0, TEST_CHUNK_SIZE, 0x30);

        // Create replacement chunk ref WITHOUT writing it to the pool
        // (no durable receipt).
        let new_chunk0 = non_durable_chunk_ref(inode_id, 2, 0, TEST_CHUNK_SIZE, 0x31);

        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE),
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk0],
        };

        let new_chunks = vec![new_chunk0];
        let new_key0 = content_chunk_object_key_for_version(inode_id, 2, 0);

        let (trimmable, deferred) =
            obsolete_extent_keys_for_chunked_rewrite(&pool, inode_id, &old_manifest, &new_chunks);

        assert!(
            trimmable.is_empty(),
            "no chunks should be trimmable when replacement not durable"
        );
        assert_eq!(deferred.len(), 1, "old chunk should be deferred");
        assert!(deferred.contains(&(old_key0, new_key0)));
    }

    #[test]
    fn retained_chunks_are_not_obsolete() {
        let mut pool = temp_pool("trim-retained");
        let inode_id = InodeId(3);

        // Write chunks at data_version 1.
        let (_old_key0, chunk0) =
            durable_chunk_ref(&mut pool, inode_id, 1, 0, TEST_CHUNK_SIZE, 0x40);

        // The "new" chunks include the same chunk (same data_version).
        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE),
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![chunk0.clone()],
        };

        let new_chunks = vec![chunk0]; // same chunk, same data_version

        let (trimmable, deferred) =
            obsolete_extent_keys_for_chunked_rewrite(&pool, inode_id, &old_manifest, &new_chunks);

        assert!(
            trimmable.is_empty(),
            "retained chunks should not be trimmable"
        );
        assert!(
            deferred.is_empty(),
            "retained chunks should not be deferred"
        );
    }

    #[test]
    fn hole_chunks_are_skipped() {
        let pool = temp_pool("trim-hole");
        let inode_id = InodeId(4);

        let hole_chunk = ContentChunkRef::hole(0, TEST_CHUNK_SIZE);

        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE),
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![hole_chunk],
        };

        let new_chunks: Vec<ContentChunkRef> = vec![];

        let (trimmable, deferred) =
            obsolete_extent_keys_for_chunked_rewrite(&pool, inode_id, &old_manifest, &new_chunks);

        assert!(trimmable.is_empty(), "hole chunks should not be trimmable");
        assert!(deferred.is_empty(), "hole chunks should not be deferred");
    }

    #[test]
    fn chunk_past_new_size_is_trimmable_unconditionally() {
        let mut pool = temp_pool("trim-shrink");
        let inode_id = InodeId(5);

        // Write old chunks (data_version 1) for a larger file.
        let (old_key0, old_chunk0) =
            durable_chunk_ref(&mut pool, inode_id, 1, 0, TEST_CHUNK_SIZE, 0x50);
        let (old_key1, old_chunk1) =
            durable_chunk_ref(&mut pool, inode_id, 1, 1, TEST_CHUNK_SIZE, 0x51);

        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE) * 2,
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk0.clone(), old_chunk1],
        };

        // New file only has chunk 0 — chunk 1 is past new file size.
        let new_chunks = vec![old_chunk0];

        let (trimmable, deferred) =
            obsolete_extent_keys_for_chunked_rewrite(&pool, inode_id, &old_manifest, &new_chunks);

        // Chunk 0 is retained (same data_version) — not obsolete.
        // Chunk 1 is past new file size — trimmable unconditionally.
        assert_eq!(
            trimmable.len(),
            1,
            "chunk past new size should be trimmable"
        );
        assert!(deferred.is_empty());
        assert!(trimmable.contains(&old_key1));
        assert!(!trimmable.contains(&old_key0));
    }

    #[test]
    fn full_replace_includes_manifest_key() {
        let mut pool = temp_pool("trim-full-replace");
        let inode_id = InodeId(6);

        // Write old chunk with durable receipt.
        let (_old_key, old_chunk) =
            durable_chunk_ref(&mut pool, inode_id, 1, 0, TEST_CHUNK_SIZE, 0x60);

        // Write new chunk with durable receipt.
        let (_new_key, new_chunk) =
            durable_chunk_ref(&mut pool, inode_id, 2, 0, TEST_CHUNK_SIZE, 0x61);

        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE),
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk],
        };

        let new_chunks = vec![new_chunk];
        let new_data_version = 2;
        let new_manifest_key = content_object_key_for_version(inode_id, new_data_version);
        let new_manifest = ContentManifestObject {
            inode_id,
            data_version: new_data_version,
            file_size: u64::from(TEST_CHUNK_SIZE),
            chunk_size: TEST_CHUNK_SIZE,
            chunks: new_chunks.clone(),
        };
        pool.put_with_receipt(
            DeviceIoClass::Data,
            new_manifest_key,
            &encode_content_manifest(&new_manifest),
        )
        .expect("put new manifest receipt");

        let (trimmable, deferred) = obsolete_extent_keys_for_full_replace(
            &pool,
            inode_id,
            &old_manifest,
            &new_chunks,
            new_data_version,
        );

        let old_manifest_key = content_object_key_for_version(inode_id, 1);
        assert!(
            trimmable.contains(&old_manifest_key),
            "old manifest key should be trimmable when new manifest receipt is durable"
        );
        // Old chunk + old manifest = 2 entries
        assert_eq!(trimmable.len(), 2);
        assert!(deferred.is_empty());
    }

    #[test]
    fn receipted_rewrite_trim_uses_emitted_layout_without_pool_revalidation() {
        let inode_id = InodeId(10);
        let old_chunk0 = ContentChunkRef {
            chunk_index: 0,
            data_version: 1,
            len: TEST_CHUNK_SIZE,
            checksum: checksum64(b"retained"),
            placement_receipt_generation: 11,
            small_map_birth: None,
        };
        let old_chunk1 = ContentChunkRef {
            chunk_index: 1,
            data_version: 1,
            len: TEST_CHUNK_SIZE,
            checksum: checksum64(b"replaced"),
            placement_receipt_generation: 12,
            small_map_birth: None,
        };
        let old_chunk2 = ContentChunkRef {
            chunk_index: 2,
            data_version: 1,
            len: TEST_CHUNK_SIZE,
            checksum: checksum64(b"removed"),
            placement_receipt_generation: 13,
            small_map_birth: None,
        };
        let new_chunk1 = ContentChunkRef {
            chunk_index: 1,
            data_version: 2,
            len: TEST_CHUNK_SIZE,
            checksum: checksum64(b"replacement"),
            placement_receipt_generation: 14,
            small_map_birth: None,
        };
        let old_layout = ContentLayout::Chunked(ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE) * 3,
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk0.clone(), old_chunk1, old_chunk2],
        });
        let new_layout = ContentLayout::Chunked(ContentManifestObject {
            inode_id,
            data_version: 2,
            file_size: u64::from(TEST_CHUNK_SIZE) * 2,
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk0, new_chunk1],
        });

        let obsolete =
            obsolete_extent_keys_after_receipted_full_replace(inode_id, &old_layout, &new_layout);
        let retained_key = content_chunk_object_key_for_version(inode_id, 1, 0);
        let replaced_key = content_chunk_object_key_for_version(inode_id, 1, 1);
        let removed_key = content_chunk_object_key_for_version(inode_id, 1, 2);
        let old_manifest_key = content_object_key_for_version(inode_id, 1);

        assert!(!obsolete.contains(&retained_key));
        assert!(obsolete.contains(&replaced_key));
        assert!(obsolete.contains(&removed_key));
        assert!(obsolete.contains(&old_manifest_key));
        assert_eq!(obsolete.len(), 3);
    }

    #[test]
    fn inline_replace_defers_until_replacement_receipt_durable() {
        let mut pool = temp_pool("trim-inline-replace");
        let inode_id = InodeId(9);
        let old_key = content_object_key_for_version(inode_id, 1);
        let new_key = content_object_key_for_version(inode_id, 2);

        let (trimmable, deferred) = obsolete_extent_keys_for_inline_replace(&pool, inode_id, 1, 2);

        assert!(trimmable.is_empty());
        assert_eq!(deferred, vec![(old_key, new_key)]);

        let replacement_payload = b"new inline";
        let replacement_record = fixture_record(inode_id, 2, replacement_payload.len() as u64);
        pool.put_with_receipt(
            DeviceIoClass::Data,
            new_key,
            &encode_content(&replacement_record, replacement_payload),
        )
        .expect("put new inline receipt");

        let (trimmable, deferred) = obsolete_extent_keys_for_inline_replace(&pool, inode_id, 1, 2);

        assert_eq!(trimmable, vec![old_key]);
        assert!(deferred.is_empty());
    }

    #[test]
    fn queue_extent_keys_inserts_into_reclaim_queue() {
        let queue = Arc::new(Mutex::new(BPlusTreeReclaimQueue::new()));
        let key1 = ObjectKey::from_name(b"test-key-1");
        let key2 = ObjectKey::from_name(b"test-key-2");

        queue_extent_keys_for_reclaim(&queue, &[key1, key2]);

        let q = queue.lock().unwrap();
        assert_eq!(q.len(), 2, "both keys should be in the reclaim queue");
    }

    #[test]
    fn deferred_trim_workflow_durable_replacement() {
        // End-to-end: write old chunk, write replacement (durable), then
        // verify the old chunk is classified as trimmable.
        let mut pool = temp_pool("trim-workflow-dur");
        let inode_id = InodeId(7);

        let (old_key, old_chunk) =
            durable_chunk_ref(&mut pool, inode_id, 1, 0, TEST_CHUNK_SIZE, 0x70);
        let (_new_key, new_chunk) =
            durable_chunk_ref(&mut pool, inode_id, 2, 0, TEST_CHUNK_SIZE, 0x71);

        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE),
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk],
        };

        let new_chunks = vec![new_chunk];

        let (trimmable, deferred) =
            obsolete_extent_keys_for_chunked_rewrite(&pool, inode_id, &old_manifest, &new_chunks);

        assert_eq!(trimmable.len(), 1);
        assert!(trimmable.contains(&old_key));
        assert!(deferred.is_empty());
    }

    #[test]
    fn deferred_trim_workflow_non_durable_replacement() {
        // End-to-end: write old chunk, create non-durable replacement ref.
        // The old chunk should be deferred, not trimmable.
        let mut pool = temp_pool("trim-workflow-nondur");
        let inode_id = InodeId(8);

        let (old_key, old_chunk) =
            durable_chunk_ref(&mut pool, inode_id, 1, 0, TEST_CHUNK_SIZE, 0x80);

        // Non-durable replacement: ref exists but no pool receipt.
        let new_chunk = non_durable_chunk_ref(inode_id, 2, 0, TEST_CHUNK_SIZE, 0x81);

        let old_manifest = ContentManifestObject {
            inode_id,
            data_version: 1,
            file_size: u64::from(TEST_CHUNK_SIZE),
            chunk_size: TEST_CHUNK_SIZE,
            chunks: vec![old_chunk],
        };

        let new_chunks = vec![new_chunk];
        let new_key = content_chunk_object_key_for_version(inode_id, 2, 0);

        let (trimmable, deferred) =
            obsolete_extent_keys_for_chunked_rewrite(&pool, inode_id, &old_manifest, &new_chunks);

        assert!(trimmable.is_empty());
        assert_eq!(deferred.len(), 1);
        assert!(deferred.contains(&(old_key, new_key)));
    }
}
