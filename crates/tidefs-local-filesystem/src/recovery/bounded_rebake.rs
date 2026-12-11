// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Signed acceptance carrier. This is not a mounted dispatch path.
use super::*;
use crate::content::{
    decode_content_layout, try_validate_chunk_bytes_with_get, validate_content_layout,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{Scope, ScopedJoinHandle};
use tidefs_local_object_store::worker_budget::{WorkerBudget, WorkerPermit};
use tidefs_local_object_store::pool::{RawReceiptIdentity, ReplacementReadSource};
use tidefs_pool_runtime::{
    FilesystemReplacementOutcome, FilesystemRootReplacement, ReplacementCommitCredit, ReplacementReadCredit,
    StagedFilesystemReplacement,
};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Grant {
    pub metadata: ReplacementReadCredit,
    pub content: ReplacementReadCredit,
    pub control: ReplacementReadCredit,
    pub final_read: ReplacementReadCredit,
}

/// The exact staged attempt and checked graph. No caller supplies the rows.
pub(crate) struct Validated<'a> {
    captured: &'a FilesystemRootReplacement,
    staged: &'a StagedFilesystemReplacement,
    evidence: Vec<(ObjectKey, RawReceiptIdentity)>,
    final_read: ReplacementReadCredit,
    pub state: FileSystemState,
}

/// An in-flight walk or a result awaiting collection. Drive and drop outside
/// the Pool owner; cancelling a request does not detach its worker.
pub(crate) struct ValidationSlot<'scope, 'a> {
    pending: Option<PendingValidation<'scope, 'a>>,
}

type ValidationResult<'a> = Result<(Validated<'a>, Grant)>;

struct PendingValidation<'scope, 'a> {
    worker: ScopedJoinHandle<'scope, ValidationResult<'a>>,
    cancelled: Arc<AtomicBool>,
    permit: WorkerPermit,
}

impl<'scope, 'a: 'scope> ValidationSlot<'scope, 'a> {
    pub(crate) fn new() -> Self {
        Self { pending: None }
    }

    pub(crate) fn start<'env>(
        &mut self,
        scope: &'scope Scope<'scope, 'env>,
        budget: &WorkerBudget,
        walk: impl FnOnce(&AtomicBool) -> ValidationResult<'a> + Send + 'scope,
    ) -> bool {
        if self.pending.is_some() {
            return false;
        }
        let Some(permit) = budget.try_reserve(1) else { return false; };
        let cancelled = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&cancelled);
        let worker = scope.spawn(move || walk(&signal));
        self.pending = Some(PendingValidation { worker, cancelled, permit });
        true
    }

    pub(crate) fn cancel(&self) {
        if let Some(pending) = &self.pending {
            pending.cancelled.store(true, Ordering::Release);
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.pending.as_ref().is_some_and(|pending| pending.worker.is_finished())
    }

    pub(crate) fn collect(&mut self) -> Option<ValidationResult<'a>> {
        let PendingValidation { worker, cancelled, permit } = self.pending.take()?;
        let result = worker.join();
        drop(permit);
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        Some(result.unwrap_or_else(|_| Err(refuse("rebake validation worker panicked"))))
    }
}

impl Drop for ValidationSlot<'_, '_> {
    fn drop(&mut self) {
        if let Some(PendingValidation { worker, cancelled, permit }) = self.pending.take() {
            cancelled.store(true, Ordering::Release);
            let _ = worker.join();
            drop(permit);
        }
    }
}

fn refuse(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

impl<'a> Validated<'a> {
    pub(crate) fn read(
        runtime: &PoolRuntime,
        captured: &'a FilesystemRootReplacement,
        staged: &'a StagedFilesystemReplacement,
        auth: RootAuthenticationKey,
        grant: &mut Grant,
    ) -> Result<Self> {
        let final_read = Self::reserve_final_read(runtime, captured, staged, grant)?;
        Self::walk(captured, staged, auth, grant, final_read, |key, body, control| {
            runtime.pool().read_raw_replacement_dependency(key, body, control)
        })
    }

    pub(crate) fn reserve_final_read(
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

    pub(crate) fn read_off_owner(
        source: ReplacementReadSource,
        captured: &'a FilesystemRootReplacement,
        staged: &'a StagedFilesystemReplacement,
        auth: RootAuthenticationKey,
        grant: &mut Grant,
        final_read: ReplacementReadCredit,
        cancelled: &AtomicBool,
        after_first_pair: impl FnOnce(),
    ) -> Result<Self> {
        let mut after_first_pair = Some(after_first_pair);
        Self::walk(captured, staged, auth, grant, final_read, |key, body, control| {
            if cancelled.load(Ordering::Acquire) {
                return Ok(None);
            }
            let pair = source.read_dependency(key, body, control)?;
            if pair.is_some() {
                if let Some(after_first_pair) = after_first_pair.take() {
                    after_first_pair();
                }
            }
            Ok(pair)
        })
    }

    fn walk(
        captured: &'a FilesystemRootReplacement,
        staged: &'a StagedFilesystemReplacement,
        auth: RootAuthenticationKey,
        grant: &mut Grant,
        final_read: ReplacementReadCredit,
        mut read_pair: impl FnMut(ObjectKey, &mut ReplacementReadCredit, &mut ReplacementReadCredit)
            -> tidefs_local_object_store::Result<Option<(Vec<u8>, PlacementReceipt, RawReceiptIdentity)>>,
    ) -> Result<Self> {
        let mut evidence = Vec::new();
        let mut read = |key, metadata| {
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
        let (bytes, _) = read(reference.object_key, true)?;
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
                read(key, true).map(|row| Some(row.0))
            })?;
        let superblock = decode_candidate_superblock(&root, &superblock_bytes)?;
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
                validate_pool_transaction_metadata_entry_with(row, &root, keyspace, |key, _| {
                    read(key, true).map(|row| row.0)
                })?
            {
                objects.insert(row.object_key, bytes);
            }
        }
        let metadata = MetadataSource::Candidate(&objects);
        let materialized = load_state_from_superblock_for_content_inspection(
            metadata,
            &superblock,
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
            &root,
            &materialized,
            &manifest,
            &superblock_bytes,
            |inode| content_rows(inode, keyspace, &signed, |key| read(key, false)),
            keyspace,
        )?;
        let mut state = materialized.state;
        state.set_inode_authority_dataset_id(*reference.dataset_id.as_bytes());
        Ok(Self {
            captured,
            staged,
            evidence,
            final_read,
            state,
        })
    }

    pub(crate) fn remaining_final_read(&self) -> ReplacementReadCredit {
        self.final_read
    }

    pub(crate) fn select(
        &mut self,
        runtime: &mut PoolRuntime,
        commit: &mut ReplacementCommitCredit,
    ) -> Result<FilesystemReplacementOutcome> {
        for batch in self.evidence.chunks(Pool::MAX_REPLACEMENT_STAGING_OBJECTS) {
            let mut rows = batch.iter();
            if !runtime
                .pool()
                .visit_raw_replacement_records(batch.iter().map(|(key, _)| *key), |key, birth| {
                    rows.next() == Some(&(key, birth))
                })
            {
                return Ok(FilesystemReplacementOutcome::EvidenceChanged);
            }
        }
        Ok(runtime.publish_filesystem_root_replacement_with_credit(
            self.captured,
            self.staged,
            &mut self.final_read,
            commit,
        )?)
    }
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
