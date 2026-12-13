// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Signed acceptance carrier. This is not a mounted dispatch path.
use super::*;
use crate::content::{
    decode_content_layout, try_validate_chunk_bytes_with_get, validate_content_layout,
};
use crate::reclaim_persistence::tests::{prepare_bounded_pages, CheckedReclaimReadWave};
use crate::reclaim_persistence::INLINE_BYTES;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread::{self, JoinHandle};
use tidefs_local_object_store::worker_budget::WorkerPermit;
use tidefs_local_object_store::pool::{RawDependencyReadQuote, RawReceiptIdentity, ReplacementReadSource};
use tidefs_pool_runtime::{
    DatasetRootRef, FilesystemReplacementOutcome, FilesystemRootReplacement, ReplacementCommitCredit, ReplacementReadCredit,
    StagedFilesystemReplacement,
};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Grant {
    pub metadata: ReplacementReadCredit,
    pub content: ReplacementReadCredit,
    pub control: ReplacementReadCredit,
    pub final_read: ReplacementReadCredit,
}

/// Assigned once at source capture. The signed path moves these balances
/// between phases; the accepting owner cannot add or replace them.
pub(crate) struct MoveCredit {
    pub reads: Grant,
    pub staging: ReplacementCommitCredit,
    pub commit: ReplacementCommitCredit,
}

pub(crate) struct StagedChunkMove {
    sealed_births: Vec<(ObjectKey, RawReceiptIdentity)>,
    credit: MoveCredit,
    captured: Arc<FilesystemRootReplacement>,
    source: DatasetRootRef,
    predecessor: PredecessorRows,
    evidence: Vec<(ObjectKey, RawReceiptIdentity)>,
    inode: InodeRecord,
    pub old_key: ObjectKey,
    pub old_receipt: PlacementReceipt,
    pub new_key: ObjectKey,
    pub new_receipt: PlacementReceipt,
}

/// Bounded authenticated rows needed for one successor. Snapshot records
/// are the only inherited bodies whose keys must change with the transaction.
struct PredecessorRows {
    root: RootCommitRecord,
    superblock: SuperblockRecord,
    auth: RootAuthenticationKey,
    entries: Vec<TransactionManifestEntry>,
    file_span: std::ops::Range<usize>,
    snapshots: Vec<(usize, Vec<u8>, Vec<u8>)>,
}

/// A read-only view of the selected source. The transport takes a pin for
/// each pair; no owner guard or append authority crosses the handoff.
pub(crate) struct ExactChunkSource {
    credit: MoveCredit,
    captured: Arc<FilesystemRootReplacement>,
    source: DatasetRootRef,
    transport: ReplacementReadSource,
}

pub(crate) enum SourceInode<'a> {
    Mounted(&'a InodeRecord, ObjectKey),
    Nomination(InodeId),
}

/// One copy derived from the exact capture and the worker's observed births.
/// The result is not publication authority and cannot be rebound to a retry.
pub(crate) struct PreparedChunkMove {
    credit: MoveCredit,
    captured: Arc<FilesystemRootReplacement>,
    source: DatasetRootRef,
    evidence: Vec<(ObjectKey, RawReceiptIdentity)>,
    predecessor: PredecessorRows,
    checked_predecessor: bool,
    cold_queue: Option<CheckedColdQueue>,
    layout: ContentManifestObject,
    old_key: ObjectKey,
    old_receipt: PlacementReceipt,
    encoded: Vec<u8>,
    inode: InodeRecord,
    chunk_index: u64,
}

impl ExactChunkSource {
    pub(crate) fn capture(runtime: &PoolRuntime, captured: &Arc<FilesystemRootReplacement>, credit: MoveCredit) -> Result<Self> {
        let source = runtime.filesystem_replacement_source(captured)
            .ok_or_else(|| refuse("rebake source capture is stale or foreign"))?;
        // Even exact restage takes one barrier per seal. The funded
        // canonical publisher costs four writes and two separate barriers.
        // These floors prove only that a shortage is final for this attempt.
        if credit.staging.data_barriers < 2 || credit.commit.writes < 4 || credit.commit.data_barriers < 2 {
            return Err(refuse("rebake cannot fund its remaining seals and selection"));
        }
        let transport = runtime.pool().replacement_read_source()?
            .ok_or_else(|| refuse("detached rebake source unavailable"))?;
        Ok(Self { credit, captured: Arc::clone(captured), source, transport })
    }

    pub(crate) fn prepare(
        self,
        auth: RootAuthenticationKey,
        source_inode: SourceInode<'_>,
        chunk_index: u64,
        cancelled: &AtomicBool,
    ) -> Result<PreparedChunkMove> {
        use TransactionManifestObjectRole::*;

        let Self { captured, source, transport, mut credit } = self;
        let grant = &mut credit.reads;
        if matches!(&source_inode, SourceInode::Mounted(inode, _) if inode.kind() != NodeKind::File) {
            return Err(refuse("rebake source is not a regular file"));
        }
        let keyspace = FilesystemObjectKeyspace::new(source.dataset_id);
        let mut evidence = Vec::new();
        let mut read = |grant: &mut Grant, key, metadata| {
            if cancelled.load(Ordering::Acquire) {
                return Err(refuse("rebake source copy cancelled"));
            }
            let body = if metadata { &mut grant.metadata } else { &mut grant.content };
            let (bytes, receipt, birth) = transport.read_dependency(key, body, &mut grant.control)?
                .ok_or_else(|| refuse("source read unavailable within rebake grant"))?;
            evidence.push((key, birth));
            Ok((bytes, receipt))
        };
        let (bytes, _) = read(grant, source.object_key, true)?;
        let root = decode_root_commit(&bytes)?;
        if blake3::hash(&bytes).as_bytes() != &source.digest
            || root.generation != source.semantic_generation
            || root.inode_count > 8 || root.manifest_entry_count > 32
        {
            return Err(refuse("invalid or oversized signed rebake predecessor"));
        }
        let (superblock_bytes, signed, _) = read_authenticated_transaction_envelope(&root, auth, keyspace, |part, key| {
            if part == TransactionEnvelopePart::Page {
                return Err(refuse("rebake source does not read paged manifests"));
            }
            read(grant, key, true).map(|row| Some(row.0))
        })?;
        let superblock = decode_candidate_superblock(&root, &superblock_bytes)?;
        let signed_row = |key, role| {
            signed.entries.iter().find(|row| row.object_key == key && row.role == role)
                .ok_or_else(|| refuse("source row missing from signed rebake predecessor"))
        };
        let inode_rows = || signed.entries.iter().enumerate().filter(|(_, row)| row.role == TransactionInode);
        let mut read_inodes = |row: &TransactionManifestEntry| {
            let (bytes, _) = read(grant, row.object_key, true)?;
            if checksum64(&bytes) != row.checksum {
                return Err(refuse("source inode checksum differs from signed rebake row"));
            }
            crate::transaction_inodes::decode_object(&bytes)
        };
        let checked_predecessor = matches!(source_inode, SourceInode::Nomination(_));
        let (inode_position, inode) = match source_inode {
            SourceInode::Mounted(inode, key) => {
                let (position, row) = inode_rows().find(|(_, row)| row.object_key == key)
                    .ok_or_else(|| refuse("source row missing from signed rebake predecessor"))?;
                let signed_inode = read_inodes(row)?.into_iter().find(|row| row == inode)
                    .ok_or_else(|| refuse("live inode differs from signed rebake source"))?;
                (position, signed_inode)
            }
            SourceInode::Nomination(id) => {
                // Inherited inode keys need not use the current transaction ID.
                // Resolve exactly one row using the same read balance as the copy.
                let mut selected = None;
                for (position, row) in inode_rows() {
                    for inode in read_inodes(row)?.into_iter().filter(|inode| inode.inode_id == id) {
                        if selected.is_some() {
                            return Err(refuse("rebake source inode appears more than once"));
                        }
                        selected = Some((position, inode));
                    }
                }
                selected.ok_or_else(|| refuse("rebake source inode is not in the signed predecessor"))?
            }
        };
        if inode.kind() != NodeKind::File || inode.size == 0 {
            return Err(refuse("rebake source is not a nonempty regular file"));
        }
        let layout_key = keyspace.content(inode.inode_id, inode.data_version);
        let expected = signed_row(layout_key, VersionedContent)?;
        let (layout_bytes, _) = read(grant, layout_key, true)?;
        if checksum64(&layout_bytes) != expected.checksum {
            return Err(refuse("source layout differs from signed rebake row"));
        }
        let (_, _, count) = decode_manifest_header(&layout_bytes)?;
        if count > 32 {
            return Err(refuse("rebake source layout exceeds row cap"));
        }
        let layout = decode_content_manifest(&layout_bytes)?;
        crate::content::validate_content_manifest(inode.inode_id, &inode, &layout)?;
        let row = layout.chunks.iter().find(|row| row.chunk_index == chunk_index && !row.is_hole())
            .ok_or_else(|| refuse("rebake source is a hole"))?;
        let old_key = keyspace.content_chunk(inode.inode_id, row.data_version, chunk_index);
        let expected = signed_row(old_key, VersionedContentChunk)?;
        let (raw, receipt) = read(grant, old_key, false)?;
        if expected.checksum != row.checksum || receipt.generation != row.placement_receipt_generation {
            return Err(refuse("rebake source chunk receipt or signed checksum changed"));
        }
        let (decoded, _) = try_validate_chunk_bytes_with_get(inode.inode_id, row, &raw, |_| Ok(None))?
            .ok_or_else(|| refuse("rebake source chunk is not an exact direct frame"))?;
        // A nonempty file has a standalone inode row. The signed layout
        // must account for its entire adjacent content span, in wire order.
        let chunks = layout.chunks.iter().filter(|row| !row.is_hole());
        let start = inode_position.checked_sub(1 + chunks.clone().count())
            .ok_or_else(|| refuse("rebake source file span is incomplete"))?;
        let file_span = start..inode_position + 1;
        let span = &signed.entries[file_span.clone()];
        if span[0].role != VersionedContent || span[0].object_key != layout_key
            || chunks.zip(&span[1..span.len() - 1]).any(|(chunk, row)| {
                row.role != VersionedContentChunk || row.checksum != chunk.checksum
                    || row.object_key != keyspace.content_chunk(inode.inode_id, chunk.data_version, chunk.chunk_index)
            })
        {
            return Err(refuse("rebake source file span differs from the signed layout"));
        }
        let mut snapshots = Vec::new();
        for (index, row) in signed.entries.iter().enumerate() {
            match row.role {
                TransactionSuperblock if row.object_key != keyspace.transaction_superblock(root.transaction_id)
                    || row.checksum != root.superblock_checksum => {
                    return Err(refuse("rebake superblock row differs from the authenticated root"));
                }
                TransactionSnapshotCatalogEntry => {
                    let (bytes, _) = read(grant, row.object_key, true)?;
                    if checksum64(&bytes) != row.checksum {
                        return Err(refuse("rebake snapshot checksum differs from signed rows"));
                    }
                    let snapshot = decode_snapshot_record(&bytes)?;
                    if row.object_key != keyspace.transaction_snapshot(root.transaction_id, &snapshot.name) {
                        return Err(refuse("rebake snapshot key differs from the authenticated transaction"));
                    }
                    snapshots.push((index, snapshot.name, bytes));
                }
                _ => {}
            }
        }
        if !signed.entries.iter().any(|row| row.role == TransactionSuperblock) {
            return Err(refuse("rebake superblock row missing from signed rows"));
        }
        if checked_predecessor {
            // Reuse the authenticated envelope and the same remaining grant.
            // Include the inherited observations in the seal's birth check.
            let state = validate_signed_graph(&root, &superblock, &superblock_bytes, &signed, keyspace, grant, read)?;
            // Mount recovery finds these in the selected graph even when
            // the separate orphan index has no record.
            if state.inodes.values().any(|inode| inode.nlink == 0) {
                return Err(refuse("exported rebake requires no zero-link inodes"));
            }
        }
        let predecessor = PredecessorRows { root, superblock, auth, entries: signed.entries, file_span, snapshots };
        let mut next = inode;
        next.data_version = next.data_version.checked_add(1)
            .ok_or_else(|| refuse("rebake data version exhausted"))?;
        let encoded = encode_content_chunk(&next, chunk_index, &decoded.bytes, &ContentCompressionPolicy::off())?;
        Ok(PreparedChunkMove {
            credit, captured, source, evidence, predecessor, checked_predecessor, cold_queue: None, layout, old_key, old_receipt: receipt, encoded,
            inode: next, chunk_index,
        })
    }
}

impl PreparedChunkMove {
    pub(crate) fn remaining_reads(&self) -> Grant {
        self.credit.reads
    }

    /// Nominations only, from the checked inline predecessor. Selection and
    /// ordinary reachability checks must still precede any retirement.
    pub(crate) fn displaced_objects(&self) -> Result<BTreeMap<ObjectKey, crate::ReclaimQueueFamily>> {
        use crate::ReclaimQueueFamily::{Extent, FilesystemMetadata};
        if !self.checked_predecessor {
            return Err(refuse("retirement nominations require a checked predecessor graph"));
        }
        let prior = &self.predecessor;
        let keyspace = FilesystemObjectKeyspace::new(self.source.dataset_id);
        let tx = prior.root.transaction_id;
        let mut keys = BTreeMap::from([
            (self.old_key, Extent),
            (prior.entries[prior.file_span.start].object_key, Extent),
            (prior.entries[prior.file_span.end - 1].object_key, FilesystemMetadata),
            (keyspace.transaction_superblock(tx), FilesystemMetadata),
            (keyspace.transaction_manifest(tx), FilesystemMetadata),
            (self.source.object_key, FilesystemMetadata),
        ]);
        keys.extend(prior.snapshots.iter().map(|(pos, _, _)| {
            (prior.entries[*pos].object_key, FilesystemMetadata)
        }));
        Ok(keys)
    }

    /// Admit the first write on the retained exported singleton. A present
    /// replay head requires ordinary recovery, even if its entries might
    /// already be covered. Then price the exact successor encodings.
    pub(crate) fn reserve_cold_receipts(
        &mut self,
        runtime: &mut PoolRuntime,
        queue_credit: &mut ReplacementReadCredit,
        marker_credit: &mut ReplacementCommitCredit,
    ) -> Result<bool> {
        if !runtime.pool().is_offline_rebake() {
            return Err(refuse("cold rebake needs an exported singleton"));
        }
        if runtime.filesystem_replacement_source(&self.captured) != Some(self.source)
            || !exact_births_current(runtime.pool(), &self.evidence)
        {
            return Ok(false);
        }
        check_exported_recovery_keys(runtime.pool(), self.source.dataset_id)?;
        if !self.checked_predecessor {
            return Err(refuse("exported rebake requires a checked predecessor graph"));
        }
        let prior = &self.predecessor;
        if prior.superblock.space_counters.reserved_bytes != runtime.filesystem_reserved_bytes(self.source.dataset_id) {
            return Err(refuse("rebake predecessor reservation disagrees with the Pool ledger"));
        }
        let keys = FilesystemObjectKeyspace::new(self.source.dataset_id);
        let Some(queue) = CheckedColdQueue::read(runtime, keys, queue_credit)? else {
            return Ok(false);
        };
        let generation = prior.successor_generation()?;
        let tx = prior.first_transaction()?;
        let (root, metadata) = prior.encode_successor(&self.inode, tx, generation, self.source.dataset_id)?;
        let mut lengths: Vec<_> = metadata.iter().map(|(_, bytes)| bytes.len()).collect();
        lengths.push(encode_root_commit(&root).len());
        if !runtime.reserve_cold_filesystem_replacement(
            &self.captured,
            [self.encoded.len(), encode_content_manifest_sparse(&self.layout).len()],
            &lengths,
            marker_credit,
        )? {
            return Ok(false);
        }
        self.cold_queue = Some(queue);
        Ok(true)
    }

    pub(crate) fn seal(self, runtime: &mut PoolRuntime) -> Result<StagedChunkMove> {
        let Self { mut credit, captured, source, evidence, mut predecessor, mut layout, old_key, old_receipt, encoded,
            inode, chunk_index, checked_predecessor, cold_queue } = self;
        if runtime.filesystem_replacement_source(&captured) != Some(source) {
            return Err(refuse("rebake source capture is stale or foreign"));
        }
        if !exact_births_current(runtime.pool(), &evidence) {
            return Err(refuse("rebake source records changed before seal"));
        }
        if runtime.pool().is_offline_rebake() {
            if !checked_predecessor {
                return Err(refuse("exported rebake requires a checked predecessor graph"));
            }
            check_exported_recovery_keys(runtime.pool(), source.dataset_id)?;
            let keys = FilesystemObjectKeyspace::new(source.dataset_id);
            if !cold_queue.is_some_and(|queue| queue.is_current(runtime, keys)) {
                return Err(refuse("exported rebake requires a current checked reclaim queue"));
            }
        }
        let keyspace = FilesystemObjectKeyspace::new(source.dataset_id);
        let new_key = keyspace.content_chunk(inode.inode_id, inode.data_version, chunk_index);
        let row_index = layout.chunks.iter().position(|row| row.chunk_index == chunk_index).expect("verified source row");
        layout.data_version = inode.data_version;
        let layout_key = keyspace.content(inode.inode_id, inode.data_version);
        let mut layout_checksum = None;
        let receipts = runtime.stage_filesystem_replacement_with_parent(
            &captured, (new_key, &encoded), layout_key, &mut credit.staging, |leaf| {
                let row = &mut layout.chunks[row_index];
                row.data_version = inode.data_version;
                row.checksum = leaf.checksum;
                row.placement_receipt_generation = leaf.generation;
                let bytes = encode_content_manifest_sparse(&layout);
                layout_checksum = Some(checksum64(&bytes));
                bytes
            },
        )?.ok_or_else(|| refuse("rebake dependencies could not be staged"))?;
        let mut sealed_births = Vec::with_capacity(2);
        if !runtime.pool().visit_raw_replacement_records([new_key, layout_key].into_iter(), |key, birth| {
            sealed_births.push((key, birth));
            true
        }) {
            return Err(refuse("rebake dependencies lost their sealed births"));
        }
        let new_receipt = receipts.into_iter().next().expect("batch contains its leaf");
        // The layout ordering is unchanged. Replace the two moved keys
        // only after the combined chunk and layout batch sealed.
        let entries = &mut predecessor.entries[predecessor.file_span.clone()];
        entries[0].object_key = layout_key;
        entries[0].checksum = layout_checksum.expect("staged layout was encoded");
        let moved = entries[1..].iter_mut().find(|row| row.object_key == old_key).expect("signed moved chunk");
        moved.object_key = new_key;
        moved.checksum = layout.chunks[row_index].checksum;
        Ok(StagedChunkMove { sealed_births, credit, captured, source, predecessor, evidence, inode, old_key, old_receipt, new_key, new_receipt })
    }
}

impl StagedChunkMove {
    pub(crate) fn inode(&self) -> &InodeRecord {
        &self.inode
    }

    pub(crate) fn first_transaction(&self) -> Result<u64> {
        self.predecessor.first_transaction()
    }

    pub(crate) fn encode_successor(
        &self, transaction_id: u64,
    ) -> Result<(RootCommitRecord, Vec<(ObjectKey, Vec<u8>)>)> {
        let first = self.first_transaction()?;
        if transaction_id < first || root_slot_for_transaction(transaction_id) != root_slot_for_transaction(first) {
            return Err(refuse("rebake successor does not advance the exact transaction slot"));
        }
        self.predecessor.encode_successor(
            &self.inode, transaction_id, self.predecessor.successor_generation()?, self.source.dataset_id,
        )
    }

    pub(crate) fn sign(self, transaction_id: u64) -> Result<SignedSuccessor> {
        let (root, pending) = self.encode_successor(transaction_id)?;
        let Self { captured, source, predecessor, credit, evidence, sealed_births, .. } = self;
        Ok(SignedSuccessor {
            captured, source, credit, evidence, sealed_births, auth: predecessor.auth,
            generation: root.generation, bytes: encode_root_commit(&root), pending,
        })
    }
}

impl PredecessorRows {
    fn first_transaction(&self) -> Result<u64> {
        next_mounted_commit_transaction_id(self.successor_generation()?, &self.root.summary())
    }

    fn successor_generation(&self) -> Result<u64> {
        self.root.generation.checked_add(1)
            .ok_or_else(|| refuse("rebake filesystem generation exhausted"))
    }

    fn encode_successor(
        &self,
        inode: &InodeRecord,
        transaction_id: u64,
        generation: u64,
        dataset: DatasetId,
    ) -> Result<(RootCommitRecord, Vec<(ObjectKey, Vec<u8>)>)> {
        let keyspace = FilesystemObjectKeyspace::new(dataset);
        let prior = self;
        let mut entries = prior.entries.clone();
        let mut superblock = prior.superblock.clone();
        superblock.generation = generation;
        let superblock_bytes = encode_superblock(&superblock);
        let superblock_checksum = checksum64(&superblock_bytes);
        let superblock_key = keyspace.transaction_superblock(transaction_id);
        let superblock_row = entries.iter_mut().find(|row| row.role == TransactionManifestObjectRole::TransactionSuperblock)
            .expect("authenticated superblock row");
        superblock_row.object_key = superblock_key;
        superblock_row.checksum = superblock_checksum;
        let inode_key = keyspace.transaction_inode(transaction_id, inode.inode_id);
        let inode_bytes = try_encode_inode(inode)?;
        let inode_row = &mut entries[prior.file_span.end - 1];
        inode_row.object_key = inode_key;
        inode_row.checksum = checksum64(&inode_bytes);
        let mut pending = vec![(inode_key, inode_bytes)];
        for (position, name, bytes) in &prior.snapshots {
            let key = keyspace.transaction_snapshot(transaction_id, name);
            entries[*position].object_key = key;
            pending.push((key, bytes.clone()));
        }
        let manifest_entry_count = entries.len() as u64;
        let manifest = encode_transaction_manifest(&TransactionManifestRecord { transaction_id, generation, entries });
        let root = sign_root_commit(&RootCommitRecord {
            slot: root_slot_for_transaction(transaction_id), transaction_id, generation,
            next_inode_id: superblock.next_inode_id, inode_count: superblock.inode_count,
            superblock_checksum, manifest_checksum: checksum64(&manifest), manifest_entry_count,
            root_authentication: Some(root_authentication_record_for_bytes(&superblock_bytes, Some(&manifest))),
        }, prior.auth)?;
        pending.push((superblock_key, superblock_bytes));
        pending.push((keyspace.transaction_manifest(transaction_id), manifest));
        Ok((root, pending))
    }

}

/// The signer never borrows the Pool. Its bytes do not authorize an append.
pub(crate) struct SignedSuccessor {
    captured: Arc<FilesystemRootReplacement>,
    source: DatasetRootRef,
    credit: MoveCredit,
    evidence: Vec<(ObjectKey, RawReceiptIdentity)>,
    sealed_births: Vec<(ObjectKey, RawReceiptIdentity)>,
    auth: RootAuthenticationKey,
    generation: u64,
    bytes: Vec<u8>,
    pending: Vec<(ObjectKey, Vec<u8>)>,
}

impl SignedSuccessor {
    pub(crate) fn encoded(&self) -> (&[u8], &[(ObjectKey, Vec<u8>)]) {
        (&self.bytes, &self.pending)
    }

    pub(crate) fn stage(mut self, runtime: &mut PoolRuntime) -> Result<StagedRootMove> {
        if runtime.filesystem_replacement_source(&self.captured) != Some(self.source) {
            return Err(refuse("rebake source capture is stale or foreign"));
        }
        if !exact_births_current(runtime.pool(), &self.evidence)
            || !exact_births_current(runtime.pool(), &self.sealed_births)
        {
            return Err(refuse("rebake records changed before successor seal"));
        }
        let entries: Vec<_> = self.pending.iter().map(|(key, bytes)| (*key, bytes.as_slice())).collect();
        let staged = runtime.stage_filesystem_replacement_root(
            &self.captured, self.generation, &self.bytes, &entries, &mut self.credit.staging,
        )?.ok_or_else(|| refuse("rebake successor could not be staged"))?;
        Ok(StagedRootMove {
            captured: self.captured, source: self.source, staged: Arc::new(staged), credit: self.credit, auth: self.auth,
        })
    }
}

fn exact_births_current(pool: &Pool, evidence: &[(ObjectKey, RawReceiptIdentity)]) -> bool {
    evidence.chunks(Pool::MAX_REPLACEMENT_STAGING_OBJECTS).all(|batch| {
        let mut rows = batch.iter();
        pool.visit_raw_replacement_records(batch.iter().map(|(key, _)| *key), |key, birth| {
            rows.next() == Some(&(key, birth))
        })
    })
}

pub(crate) struct StagedRootMove {
    captured: Arc<FilesystemRootReplacement>,
    source: DatasetRootRef,
    staged: Arc<StagedFilesystemReplacement>,
    credit: MoveCredit,
    auth: RootAuthenticationKey,
}

impl StagedRootMove {
    pub(crate) fn staged(&self) -> &Arc<StagedFilesystemReplacement> {
        &self.staged
    }

    pub(crate) fn prepare_validation(mut self, runtime: &PoolRuntime) -> Result<ValidationJob> {
        if runtime.filesystem_replacement_source(&self.captured) != Some(self.source) {
            return Err(refuse("rebake source capture is stale or foreign"));
        }
        let final_read = Validated::reserve_final_read(runtime, &self.captured, &self.staged, &mut self.credit.reads)?;
        let transport = runtime.pool().replacement_read_source()?
            .ok_or_else(|| refuse("detached rebake validation unavailable"))?;
        Ok(ValidationJob { staged: self, transport, final_read })
    }
}

pub(crate) struct ValidationJob {
    staged: StagedRootMove,
    transport: ReplacementReadSource,
    final_read: ReplacementReadCredit,
}

impl ValidationJob {
    pub(crate) fn remaining_reads(&self) -> Grant {
        self.staged.credit.reads
    }

    pub(crate) fn final_read(&self) -> ReplacementReadCredit {
        self.final_read
    }

    pub(crate) fn run(self, cancelled: &AtomicBool, after_first_pair: impl FnOnce()) -> (Result<Validated>, Grant) {
        let Self { staged, transport, final_read } = self;
        let StagedRootMove { captured, staged, mut credit, auth, .. } = staged;
        let mut after_first_pair = Some(after_first_pair);
        let result = Validated::walk(captured, staged, auth, &mut credit.reads, final_read, credit.commit, |key, body, control| {
            if cancelled.load(Ordering::Acquire) {
                return Ok(None);
            }
            let pair = transport.read_dependency(key, body, control)?;
            if pair.is_some() {
                if let Some(after_first_pair) = after_first_pair.take() {
                    after_first_pair();
                }
            }
            Ok(pair)
        });
        (result, credit.reads)
    }
}

/// The exact staged attempt and checked graph. No caller supplies the rows.
pub(crate) struct Validated {
    captured: Arc<FilesystemRootReplacement>,
    staged: Arc<StagedFilesystemReplacement>,
    evidence: Vec<(ObjectKey, RawReceiptIdentity)>,
    final_read: ReplacementReadCredit,
    commit: ReplacementCommitCredit,
    selection_started: bool,
    pub state: FileSystemState,
}

/// One reusable acceptance worker and at most one admitted job. The
/// supervisor polls outside the Pool owner; shutdown joins outside it too.
pub(crate) struct PreparationLane<T> {
    submit: Option<SyncSender<PreparationJob<T>>>,
    complete: Receiver<Result<T>>,
    worker: Option<JoinHandle<()>>,
    pending: Option<PendingPreparation<T>>,
}

type Prepare<T> = Box<dyn FnOnce(&AtomicBool) -> Result<T> + Send>;
type PreparationJob<T> = (Prepare<T>, Arc<AtomicBool>);

struct PendingPreparation<T> {
    cancelled: Arc<AtomicBool>,
    result: Option<Result<T>>,
    _permit: WorkerPermit,
    _member_io: Option<std::fs::File>,
}

impl<T: Send + 'static> PreparationLane<T> {
    pub(crate) fn new() -> std::io::Result<Self> {
        Self::new_notifying(|| {})
    }

    // The carrier wake must follow delivery, not merely the last member read.
    pub(crate) fn new_notifying(notify: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let (submit, jobs) = mpsc::sync_channel::<PreparationJob<T>>(1);
        let (finished, complete) = mpsc::sync_channel(1);
        let worker = thread::Builder::new().name("tidefs-qa-rebake".into()).spawn(move || {
            while let Ok((prepare, cancelled)) = jobs.recv() {
                let result = prepare(&cancelled);
                if finished.send(result).is_err() {
                    break;
                }
                notify();
            }
        })?;
        Ok(Self { submit: Some(submit), complete, worker: Some(worker), pending: None })
    }

    pub(crate) fn start(
        &mut self,
        reserve: impl FnOnce() -> Option<WorkerPermit>,
        prepare: impl FnOnce(&AtomicBool) -> Result<T> + Send + 'static,
    ) -> bool {
        self.start_with_member_io(reserve, None, prepare)
    }

    pub(crate) fn start_with_member_io(
        &mut self,
        reserve: impl FnOnce() -> Option<WorkerPermit>,
        member_io: Option<std::fs::File>,
        prepare: impl FnOnce(&AtomicBool) -> Result<T> + Send + 'static,
    ) -> bool {
        if self.pending.is_some() {
            return false;
        }
        let Some(submit) = &self.submit else { return false; };
        let Some(permit) = reserve() else { return false; };
        let cancelled = Arc::new(AtomicBool::new(false));
        if submit.try_send((Box::new(prepare), Arc::clone(&cancelled))).is_err() {
            return false;
        }
        self.pending = Some(PendingPreparation {
            cancelled, result: None, _permit: permit, _member_io: member_io,
        });
        true
    }

    pub(crate) fn is_finished(&mut self) -> bool {
        let Some(pending) = &mut self.pending else { return false; };
        if pending.result.is_none() {
            pending.result = match self.complete.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(refuse("rebake preparation worker stopped"))),
            };
        }
        pending.result.is_some()
    }

    /// None means no terminal result yet. A collected cancellation is
    /// distinguishable from a still-running job and never returns evidence.
    pub(crate) fn try_collect(&mut self) -> Option<PreparationResult<T>> {
        if !self.is_finished() {
            return None;
        }
        Some(self.pending.take().expect("terminal job").finish())
    }

    /// A ready result and its permit stay in the lane while foreground owns
    /// the Pool. Collection only delivers evidence, not mutation authority.
    pub(crate) fn try_collect_for_owner(
        &mut self,
        shared: &crate::SharedPoolDatasetOwner,
        demand: &AtomicBool,
    ) -> Option<PreparationResult<T>> {
        if !self.is_finished() {
            return None;
        }
        let owner = match shared.owner.try_lock() {
            Ok(owner) => owner,
            Err(std::sync::TryLockError::WouldBlock) => return None,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                drop(poisoned);
                self.cancel();
                return self.try_collect();
            }
        };
        if demand.load(Ordering::Acquire) {
            self.cancel();
        }
        let pending = self.pending.take().expect("terminal job");
        drop(owner);
        Some(pending.finish())
    }
}

impl<T> PendingPreparation<T> {
    fn finish(mut self) -> PreparationResult<T> {
        if self.cancelled.load(Ordering::Acquire) {
            PreparationResult::Cancelled
        } else {
            PreparationResult::Finished(self.result.take().expect("terminal result"))
        }
    }
}

pub(crate) enum PreparationResult<T> {
    Cancelled,
    Finished(Result<T>),
}

impl<T> PreparationLane<T> {
    pub(crate) fn cancel(&self) {
        if let Some(pending) = &self.pending {
            pending.cancelled.store(true, Ordering::Release);
        }
    }

    pub(crate) fn close(&mut self) {
        self.submit.take();
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = self.complete.try_recv();
        self.pending.take();
    }
}

impl<T> Drop for PreparationLane<T> {
    fn drop(&mut self) {
        self.close();
    }
}

fn refuse(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

enum CheckedColdQueue {
    Paged(CheckedReclaimReadWave),
    Inline(RawDependencyReadQuote),
    Absent,
}

impl CheckedColdQueue {
    fn read(
        runtime: &PoolRuntime,
        keys: FilesystemObjectKeyspace,
        credit: &mut ReplacementReadCredit,
    ) -> Result<Option<Self>> {
        let pool = runtime.pool();
        if runtime.filesystem_reclaim_index_reference(keys.dataset_id()).is_some() {
            let max_body = tidefs_pool_runtime::filesystem_reclaim_index::MAX_PAGE_ENTRIES
                * crate::ReclaimQueueEntry::ENCODED_SIZE;
            let Some(wave) = prepare_bounded_pages(runtime, keys, credit, 256, max_body as u64)? else {
                return Ok(None);
            };
            let Some(source) = pool.replacement_read_source()? else { return Ok(None); };
            return Ok(wave.read(&source)?.map(Self::Paged));
        }
        let key = keys.scope(crate::filesystem_reclaim_queue_object_key());
        if pool.absent_data_has_no_raw_retirement(key) {
            return Ok(Some(Self::Absent));
        }
        let Some(quote) = pool.quote_raw_dependency_read(key, INLINE_BYTES as u64) else {
            return Ok(None);
        };
        let Some((bytes, _)) = pool.read_quoted_raw_dependency(&quote, credit)? else { return Ok(None); };
        let invalid = || refuse("invalid exported rebake inline reclaim queue");
        let queue = crate::BPlusTreeReclaimQueue::decode(&bytes).map_err(|_| invalid())?;
        queue.validate().map_err(|_| invalid())?;
        Ok(Some(Self::Inline(quote)))
    }

    fn is_current(&self, runtime: &PoolRuntime, keys: FilesystemObjectKeyspace) -> bool {
        let has_index = runtime.filesystem_reclaim_index_reference(keys.dataset_id()).is_some();
        let pool = runtime.pool();
        match self {
            Self::Paged(wave) => has_index && wave.is_current(runtime),
            Self::Inline(quote) => !has_index && pool.raw_dependency_quote_is_current(quote),
            Self::Absent => !has_index && pool.absent_data_has_no_raw_retirement(
                keys.scope(crate::filesystem_reclaim_queue_object_key()),
            ),
        }
    }
}

fn check_exported_recovery_keys(pool: &Pool, dataset: DatasetId) -> Result<()> {
    // On the retained singleton the settled index also finds the objects
    // ordinary recovery would load. Do not fetch or retire either object.
    let keys = FilesystemObjectKeyspace::new(dataset);
    let raw = pool.raw_primary_store();
    if raw.location_of(keys.intent_log_head()).is_some() {
        return Err(refuse("exported rebake requires an absent intent log head"));
    }
    if raw.location_of(keys.orphan_index()).is_some() {
        return Err(refuse("exported rebake requires an absent orphan index"));
    }
    Ok(())
}

fn validate_signed_graph(
    root: &RootCommitRecord,
    superblock: &SuperblockRecord,
    superblock_bytes: &[u8],
    manifest: &TransactionManifestRecord,
    keyspace: FilesystemObjectKeyspace,
    grant: &mut Grant,
    mut read: impl FnMut(&mut Grant, ObjectKey, bool) -> Result<(Vec<u8>, PlacementReceipt)>,
) -> Result<FileSystemState> {
    // Each signed row needs a body and at least two receipt reads.
    // The envelope already read the superblock. Charge exact costs at issue.
    use TransactionManifestObjectRole::*;
    let (mut metadata_reads, mut content_reads) = (0, 0);
    for row in &manifest.entries {
        match row.role {
            TransactionSuperblock => (),
            TransactionInode | TransactionDirectory | DirectoryPage
            | TransactionSnapshotCatalogEntry | TransactionExtentMap => metadata_reads += 1,
            VersionedContent | VersionedContentChunk => content_reads += 1,
        }
    }
    if grant.metadata.reads < metadata_reads
        || grant.content.reads < content_reads
        || grant.control.reads < 2 * (metadata_reads + content_reads)
    {
        return Err(refuse("rebake read grant cannot cover signed rows"));
    }
    if superblock
        .inode_allocation_bitmap
        .iter()
        .map(|word| u64::from(word.count_ones()))
        .sum::<u64>()
        != root.inode_count
    {
        return Err(refuse("rebake bitmap differs from the signed inode count"));
    }
    let mut objects = BTreeMap::new();
    for row in &manifest.entries {
        if let Some(bytes) =
            validate_pool_transaction_metadata_entry_with(row, root, keyspace, |key, _| {
                read(grant, key, true).map(|row| row.0)
            })?
        {
            objects.insert(row.object_key, bytes);
        }
    }
    let metadata = MetadataSource::Candidate(&objects);
    let materialized = load_state_from_superblock_for_content_inspection(
        metadata,
        superblock,
        root.transaction_id,
        &manifest.entries,
        keyspace,
    )?;
    let signed: BTreeMap<_, _> = manifest
        .entries
        .iter()
        .map(|row| (row.object_key, row))
        .collect();
    validate_transaction_manifest_matches_loaded_state_with_content(
        metadata,
        root,
        &materialized,
        manifest,
        superblock_bytes,
        |inode| content_rows(inode, keyspace, &signed, |key| read(grant, key, false)),
        keyspace,
    )?;
    Ok(materialized.state)
}

impl Validated {
    /// Independent serial diagnostic; never supplies the live worker result.
    pub(crate) fn read_for_diagnosis(
        runtime: &PoolRuntime,
        captured: &Arc<FilesystemRootReplacement>,
        staged: &Arc<StagedFilesystemReplacement>,
        auth: RootAuthenticationKey,
        grant: &mut Grant,
        commit: ReplacementCommitCredit,
    ) -> Result<Self> {
        let final_read = Self::reserve_final_read(runtime, captured, staged, grant)?;
        Self::walk(Arc::clone(captured), Arc::clone(staged), auth, grant, final_read, commit, |key, body, control| {
            runtime.pool().read_raw_replacement_dependency(key, body, control)
        })
    }

    fn reserve_final_read(
        runtime: &PoolRuntime,
        captured: &FilesystemRootReplacement,
        staged: &StagedFilesystemReplacement,
        grant: &mut Grant,
    ) -> Result<ReplacementReadCredit> {
        let final_read = runtime
            .quote_filesystem_replacement_read(captured, staged)
            .ok_or_else(|| refuse("staged root read unavailable"))?;
        let (Some(reads), Some(bytes)) = (
            grant.final_read.reads.checked_sub(final_read.reads),
            grant.final_read.bytes.checked_sub(final_read.bytes),
        ) else {
            return Err(refuse("staged root reread exceeds its reserve"));
        };
        grant.final_read = ReplacementReadCredit { reads, bytes };
        Ok(final_read)
    }

    fn walk(
        captured: Arc<FilesystemRootReplacement>,
        staged: Arc<StagedFilesystemReplacement>,
        auth: RootAuthenticationKey,
        grant: &mut Grant,
        final_read: ReplacementReadCredit,
        commit: ReplacementCommitCredit,
        mut read_pair: impl FnMut(ObjectKey, &mut ReplacementReadCredit, &mut ReplacementReadCredit)
            -> tidefs_local_object_store::Result<Option<(Vec<u8>, PlacementReceipt, RawReceiptIdentity)>>,
    ) -> Result<Self> {
        let mut evidence = Vec::new();
        let mut read = |grant: &mut Grant, key, metadata| {
            let body = if metadata {
                &mut grant.metadata
            } else {
                &mut grant.content
            };
            let (bytes, receipt, birth) = read_pair(key, body, &mut grant.control)?
                .ok_or_else(|| refuse("dependency unavailable within rebake grant"))?;
            evidence.push((key, birth));
            Ok((bytes, receipt))
        };
        let reference = staged.reference();
        let (bytes, _) = read(grant, reference.object_key, true)?;
        let root = decode_root_commit(&bytes)?;
        if blake3::hash(&bytes).as_bytes() != &reference.digest
            || root.generation != reference.semantic_generation
        {
            return Err(refuse("staged root does not match the typed reference"));
        }
        validate_root_authentication_record(&root, auth)?;
        if root.inode_count > 8 || root.manifest_entry_count > 32 {
            return Err(refuse("rebake exceeds signed graph caps"));
        }
        let keyspace = FilesystemObjectKeyspace::new(reference.dataset_id);
        let (superblock_bytes, manifest, _) =
            read_authenticated_transaction_envelope(&root, auth, keyspace, |part, key| {
                if part == TransactionEnvelopePart::Page {
                    return Err(refuse("rebake does not read paged manifests"));
                }
                read(grant, key, true).map(|row| Some(row.0))
            })?;
        let superblock = decode_candidate_superblock(&root, &superblock_bytes)?;
        let mut state = validate_signed_graph(
            &root, &superblock, &superblock_bytes, &manifest, keyspace, grant, read,
        )?;
        state.set_inode_authority_dataset_id(*reference.dataset_id.as_bytes());
        Ok(Self {
            captured,
            staged,
            evidence,
            final_read,
            commit,
            selection_started: false,
            state,
        })
    }

    pub(crate) fn remaining_final_read(&self) -> ReplacementReadCredit {
        self.final_read
    }

    pub(crate) fn remaining_commit(&self) -> ReplacementCommitCredit {
        self.commit
    }

    pub(crate) fn select(&mut self, runtime: &mut PoolRuntime) -> Result<FilesystemReplacementOutcome> {
        Ok(self.select_after_admission(runtime, || Ok(true))?.expect("unconditional admission"))
    }

    fn select_after_admission(
        &mut self,
        runtime: &mut PoolRuntime,
        admit: impl FnOnce() -> Result<bool>,
    ) -> Result<Option<FilesystemReplacementOutcome>> {
        if self.selection_started {
            return Err(refuse("rebake selection already attempted"));
        }
        if !exact_births_current(runtime.pool(), &self.evidence) {
            self.selection_started = true;
            return Ok(Some(FilesystemReplacementOutcome::EvidenceChanged));
        }
        // The attached filesystem can still name the same root after a
        // sibling commit. Reject the obsolete Pool capture before the
        // installer withdraws views. Let Runtime classify the refusal so
        // owner/attempt checks and the reopen fence keep their precedence.
        if runtime.filesystem_replacement_source(&self.captured).is_some() && !admit()? {
            return Ok(None);
        }
        self.selection_started = true;
        Ok(Some(runtime.publish_filesystem_root_replacement_with_credit(
            &self.captured,
            &self.staged,
            &mut self.final_read,
            &mut self.commit,
        )?))
    }
}

/// Select and install the fixture's single-file move under one owner borrow.
/// The trusted staging input already preserves bytes, holes and namespace;
/// signed validation alone does not establish that equivalence. Hand the
/// displaced cache entry back for disposal, not to the borrowed Pool owner.
pub(crate) fn try_select_and_install_file(
    shared: &crate::SharedPoolDatasetOwner,
    validated: &mut Validated,
    predecessor: tidefs_pool_runtime::DatasetRootRef,
    inode: InodeId,
    demand: &AtomicBool,
) -> Result<Option<(FilesystemReplacementOutcome, Option<crate::inode_cache::DisplacedCachedInode>)>> {
    if demand.load(Ordering::Acquire) {
        return Ok(None);
    }
    let mut guard = match shared.try_borrow_checked() {
        Ok(guard) => guard,
        Err(tidefs_types_vfs_core::Errno::EBUSY) => return Ok(None),
        Err(_) => return Err(refuse("rebake owner unavailable")),
    };
    if demand.load(Ordering::Acquire) {
        return Ok(None);
    }
    // Keep clean refusals above the selector from withdrawing any view.
    let owner = &mut *guard.owner;
    owner.ensure_mutation_allowed("install signed rebake")?;
    let successor = validated.staged.reference();
    if successor.dataset_id != predecessor.dataset_id
        || owner.mounted_dataset_id() != *successor.dataset_id.as_bytes()
        || owner.store.dataset_root(predecessor.dataset_id) != Some(&predecessor)
        || owner.mounted_mutation_quiescence_failure_with::<true>().is_some()
    {
        return Err(refuse("rebake live predecessor unavailable"));
    }
    let fs = &mut owner.filesystem;
    let state = &mut fs.state;
    let next = &validated.state;
    if state.generation != predecessor.semantic_generation || next.generation != successor.semantic_generation {
        return Err(refuse("rebake filesystem generation changed"));
    }
    if state.inodes.len() > 8
        || state.inodes.len() != next.inodes.len()
        || state.committed_inode_keys.len() != next.committed_inode_keys.len()
        || state.committed_inode_keys.iter().any(|(id, key)| {
            *id != inode && next.committed_inode_keys.get(id) != Some(key)
        })
        || state.committed_directory_keys != next.committed_directory_keys
        || state.snapshots != next.snapshots
    {
        return Err(refuse("rebake live update exceeds one inode"));
    }
    // Recovery queues even retained maps for a later allocator visit. The
    // tracking flag is not an edit; compare the small exact maps instead.
    let live_maps = state.extent_maps.try_lock().map_err(|_| refuse("live extent maps unavailable"))?;
    let signed_maps = next.extent_maps.try_lock().map_err(|_| refuse("signed extent maps unavailable"))?;
    if live_maps.len() != signed_maps.len() || live_maps.len() > 8
        || live_maps.iter().any(|(id, live)| {
            let Some(signed) = signed_maps.get(id) else { return true; };
            live.inner().entry_count() > 32 || signed.inner().entry_count() > 32
                || match (live.lookup_range(0, u64::MAX), signed.lookup_range(0, u64::MAX)) {
                    (Ok(live), Ok(signed)) => live != signed,
                    _ => true,
                }
        })
        || state.last_extent_map_write_tx != next.last_extent_map_write_tx
    {
        return Err(refuse("rebake must preserve live extent maps"));
    }
    drop(signed_maps);
    drop(live_maps);
    let replacement = next.inodes.get(&inode).ok_or_else(|| refuse("missing successor inode"))?.clone();
    let key = *next.committed_inode_keys.get(&inode).ok_or_else(|| refuse("missing signed inode key"))?;
    let records = Arc::get_mut(&mut state.inodes).ok_or_else(|| refuse("rebake inode map is shared"))?;
    let record = records.get_mut(&inode).ok_or_else(|| refuse("missing live inode slot"))?;
    let mut same_file = record.clone();
    same_file.data_version = replacement.data_version;
    if record.kind() != NodeKind::File || record.data_version >= replacement.data_version || same_file != replacement {
        return Err(refuse("rebake must preserve the live file attributes"));
    }
    let committed_key = state.committed_inode_keys.get_mut(&inode).ok_or_else(|| refuse("missing live inode key slot"))?;
    let mut cache = fs.inode_cache.try_borrow_mut().map_err(|_| refuse("rebake inode cache is borrowed"))?;

    // Unlike an append-only staging step, selection closes detached
    // admission for every attached dataset. Already pinned reads keep
    // custody. Publishing a new view needs the same Pool owner borrow.
    if !shared.supports_open_read() {
        return Err(refuse("rebake read view scope unavailable"));
    }
    let outcome = validated.select_after_admission(&mut owner.store, || {
        let mut views = match shared.open_file_reads.try_lock() {
            Ok(views) => views,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(refuse("rebake read views unavailable")),
        };
        if demand.load(Ordering::Acquire) {
            return Ok(false);
        }
        views.fill(None);
        Ok(true)
    })?;
    let Some(outcome) = outcome else { return Ok(None); };
    let displaced = if outcome == FilesystemReplacementOutcome::Selected {
        *record = replacement;
        *committed_key = key;
        state.generation = successor.semantic_generation;
        cache.invalidate_for_disposal(inode)
    } else {
        None
    };
    drop(cache);
    drop(guard);
    Ok(Some((outcome, displaced)))
}

fn content_rows(
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    signed: &BTreeMap<ObjectKey, &TransactionManifestEntry>,
    mut read: impl FnMut(ObjectKey) -> Result<(Vec<u8>, PlacementReceipt)>,
) -> Result<Vec<TransactionManifestEntry>> {
    use TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
    if inode.size == 0 {
        return Ok(Vec::new());
    }
    let key = keyspace.content(inode.inode_id, inode.data_version);
    let row = signed
        .get(&key)
        .copied()
        .filter(|row| row.role == VersionedContent)
        .ok_or_else(|| refuse("rebake layout missing from signed rows"))?;
    let (bytes, _) = read(key)?;
    if checksum64(&bytes) != row.checksum {
        return Err(refuse("rebake layout checksum mismatch"));
    }
    let layout = decode_content_layout(&bytes)?;
    validate_content_layout(inode.inode_id, inode, &layout)?;
    let mut rows = vec![row.clone()];
    if let ContentLayout::Chunked(layout) = layout {
        for chunk in layout.chunks.iter().filter(|chunk| !chunk.is_hole()) {
            let key = keyspace.content_chunk(inode.inode_id, chunk.data_version, chunk.chunk_index);
            let row = signed
                .get(&key)
                .copied()
                .filter(|row| row.role == VersionedContentChunk && row.checksum == chunk.checksum)
                .ok_or_else(|| refuse("rebake chunk missing from signed rows"))?;
            let (bytes, receipt) = read(key)?;
            if receipt.generation != chunk.placement_receipt_generation
                || try_validate_chunk_bytes_with_get(inode.inode_id, chunk, &bytes, |_| {
                    Err(refuse("rebake does not read dedup redirect targets"))
                })?
                .is_none()
            {
                return Err(refuse("rebake chunk disagrees with signed layout"));
            }
            rows.push(row.clone());
        }
    }
    Ok(rows)
}
