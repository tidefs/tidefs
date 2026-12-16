// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::{hash_map::Entry, BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Mutex, MutexGuard};

use tidefs_dataset_lifecycle::DatasetId;
use tidefs_local_object_store::{
    checksum64, pool::Pool, DeviceIoClass, LocalObjectStore, ObjectKey, StoreError,
};
use tidefs_pool_runtime::{DatasetRootKind, DatasetRootUpdate, PoolRuntime};
use tidefs_reclaim_queue_core::BPlusTreeReclaimQueue;
use tidefs_types_vfs_core::InodeId;

use crate::constants::*;
use crate::content::{
    ContentVerificationWorkers, MountedContentReadAuthority, PublicationChunkEvidence,
};
use crate::decode_content_layout;
#[cfg(test)]
use crate::dedup::DedupIndex;
use crate::encoding::*;
use crate::error::FileSystemError;
use crate::object_keys::*;
use crate::read_content_chunk_from_store;
#[cfg(test)]
use crate::read_content_from_store;
use crate::records::*;
use crate::types::*;
use crate::validate_content_layout;
#[cfg(test)]
use crate::write_chunked_content;
use crate::FileSystemState;
use crate::Result;

trait TransactionMetadataStore {
    fn get_transaction_metadata(&self, key: ObjectKey) -> Result<Option<Vec<u8>>>;

    fn put_transaction_metadata(&mut self, key: ObjectKey, payload: &[u8]) -> Result<()>;

    fn put_extent_page(&mut self, key: ObjectKey, payload: &[u8]) -> Result<()> {
        self.put_transaction_metadata(key, payload)
    }
}

impl TransactionMetadataStore for LocalObjectStore {
    fn get_transaction_metadata(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        Ok(self.get(key)?)
    }

    fn put_transaction_metadata(&mut self, key: ObjectKey, payload: &[u8]) -> Result<()> {
        self.put(key, payload)?;
        Ok(())
    }
}

mod manifest_pages;
use manifest_pages::VerifiedPages;

pub(crate) use manifest_pages::requires_pages as manifest_requires_pages;
pub(crate) use manifest_pages::check_page_length as check_manifest_page_length;

pub(crate) fn manifest_page_keys(
    keyspace: FilesystemObjectKeyspace,
    transaction_id: u64,
    marker: &[u8],
    expected_entries: Option<u64>,
) -> Result<Option<(usize, impl Iterator<Item = ObjectKey>)>> {
    Ok(
        manifest_pages::page_refs(marker, transaction_id, expected_entries)?
            .map(|(len, pages)| (len, pages.into_iter().map(move |page| page.key(keyspace)))),
    )
}

pub(crate) fn read_transaction_manifest_payload(
    keyspace: FilesystemObjectKeyspace,
    transaction_id: u64,
    stored: Vec<u8>,
    expected_entries: Option<u64>,
    mut read_page: impl FnMut(ObjectKey) -> Result<Option<Vec<u8>>>,
) -> Result<Vec<u8>> {
    manifest_pages::read(
        stored,
        transaction_id,
        expected_entries,
        |page| read_page(page.key(keyspace)),
        |_, _| {},
    )
}

#[cfg(any(test, feature = "replication-io"))]
pub(crate) fn get_pool_transaction_manifest_payload(
    pool: &Pool,
    keyspace: FilesystemObjectKeyspace,
    root: &RootCommitRecord,
) -> Result<Option<Vec<u8>>> {
    get_pool_transaction_metadata(pool, keyspace.transaction_manifest(root.transaction_id))?
        .map(|stored| {
            read_transaction_manifest_payload(
                keyspace,
                root.transaction_id,
                stored,
                Some(root.manifest_entry_count),
                |page| get_pool_transaction_metadata(pool, page),
            )
        })
        .transpose()
}

fn get_pool_transaction_metadata(pool: &Pool, key: ObjectKey) -> Result<Option<Vec<u8>>> {
    Ok(pool
        .get_with_current_receipt(DeviceIoClass::Metadata, key)?
        .map(|(payload, _receipt)| payload))
}

struct PoolTransactionMetadataBatch<'a> {
    pool: &'a Pool,
    pending: BTreeMap<ObjectKey, Vec<u8>>,
    // These content-derived keys do not change with the proposed transaction
    // number. They still pass through the Pool's strict immutable batch seal.
    extent_pages: BTreeSet<ObjectKey>,
}

impl<'a> PoolTransactionMetadataBatch<'a> {
    fn new(pool: &'a Pool) -> Self {
        Self {
            pool,
            pending: BTreeMap::new(),
            extent_pages: BTreeSet::new(),
        }
    }

    fn transaction_keys_are_vacant(&self) -> Result<bool> {
        Ok(self.pool.prepublication_metadata_keys_are_vacant(
            self.pending.keys().filter(|key| !self.extent_pages.contains(*key)).copied(),
        )?)
    }

    fn into_entries(self) -> Vec<(ObjectKey, Vec<u8>)> {
        self.pending.into_iter().collect()
    }
}

impl TransactionMetadataStore for PoolTransactionMetadataBatch<'_> {
    fn get_transaction_metadata(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        if let Some(payload) = self.pending.get(&key) {
            return Ok(Some(payload.clone()));
        }
        get_pool_transaction_metadata(self.pool, key)
    }

    fn put_transaction_metadata(&mut self, key: ObjectKey, payload: &[u8]) -> Result<()> {
        if let Some(current) = self.pending.get(&key) {
            if current.as_slice() != payload {
                return Err(FileSystemError::CorruptState {
                    reason: "filesystem transaction metadata repeats a key with different payload",
                });
            }
            return Ok(());
        }
        self.pending.insert(key, payload.to_vec());
        Ok(())
    }

    fn put_extent_page(&mut self, key: ObjectKey, payload: &[u8]) -> Result<()> {
        self.put_transaction_metadata(key, payload)?;
        self.extent_pages.insert(key);
        Ok(())
    }
}

/// Operation-local lookup over one authenticated transaction manifest.
///
/// A mounted commit must validate and write every changed object, but it must
/// not turn a per-inode durability barrier into a filesystem-wide scrub. Clean
/// objects retain their immutable key and checksum from the canonical prior
/// root. Reopen and the scrub path remain responsible for reading and checking
/// every retained payload.
impl IndexedTransactionManifest {
    fn matching_metadata_entry(
        &self,
        key: ObjectKey,
        role: TransactionManifestObjectRole,
        current_bytes: &[u8],
        missing_reason: &'static str,
    ) -> Result<Option<TransactionManifestEntry>> {
        let entry = self.entry(key).ok_or(FileSystemError::CorruptState {
            reason: missing_reason,
        })?;
        if entry.role != role {
            return Err(FileSystemError::CorruptState {
                reason: "clean metadata key has the wrong committed manifest role",
            });
        }
        Ok((entry.checksum == checksum64(current_bytes)).then(|| entry.clone()))
    }

    fn content_entries(
        &self,
        inode: &InodeRecord,
        inode_key: ObjectKey,
        keyspace: FilesystemObjectKeyspace,
    ) -> Result<&[TransactionManifestEntry]> {
        let content_key = keyspace.scope(content_object_key_for_version(
            inode.inode_id,
            inode.data_version,
        ));
        self.content_entries_between(content_key, inode_key)
    }

    fn content_entries_between(
        &self,
        content_key: ObjectKey,
        inode_key: ObjectKey,
    ) -> Result<&[TransactionManifestEntry]> {
        let position = self
            .position(content_key)
            .ok_or(FileSystemError::CorruptState {
                reason: "clean inode has no committed content manifest entry",
            })?;
        let first = &self.manifest().entries[position];
        if first.role != TransactionManifestObjectRole::VersionedContent {
            return Err(FileSystemError::CorruptState {
                reason: "clean inode content key has the wrong committed manifest role",
            });
        }

        let mut cursor = position + 1;
        while self
            .manifest()
            .entries
            .get(cursor)
            .is_some_and(|entry| entry.role == TransactionManifestObjectRole::VersionedContentChunk)
        {
            cursor += 1;
        }

        let terminator =
            self.manifest()
                .entries
                .get(cursor)
                .ok_or(FileSystemError::CorruptState {
                    reason: "clean inode content entries have no owning inode entry",
                })?;
        if terminator.role != TransactionManifestObjectRole::TransactionInode
            || terminator.object_key != inode_key
        {
            return Err(FileSystemError::CorruptState {
                reason: "clean inode content entries do not terminate at their owning inode",
            });
        }
        Ok(&self.manifest().entries[position..cursor])
    }
}

struct AuthenticatedPredecessor {
    root_code: RootAuthenticationCode,
    manifest: IndexedTransactionManifest,
    pages: VerifiedPages,
}

fn load_authenticated_runtime_manifest(
    runtime: &PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
) -> Result<(AuthenticatedPredecessor, Vec<ObjectKey>)> {
    let root_bytes = runtime.load_dataset_root(dataset_id, DatasetRootKind::Filesystem)?;
    let root = decode_root_commit(&root_bytes)?;
    let authentication = validate_root_authentication_record(&root, root_authentication_key)?;
    if !root.has_manifest() {
        return Err(FileSystemError::CorruptState {
            reason: "canonical filesystem root has no transaction manifest",
        });
    }

    let keyspace = FilesystemObjectKeyspace::new(dataset_id);
    let key = keyspace.transaction_manifest(root.transaction_id);
    let stored = get_pool_transaction_metadata(runtime.pool(), key)?.ok_or(
        FileSystemError::CorruptState {
            reason: "canonical filesystem transaction manifest is missing",
        },
    )?;
    let mut objects = vec![keyspace.transaction_superblock(root.transaction_id), key];
    let mut pages = Vec::new();
    let manifest_bytes = manifest_pages::read(
        stored,
        root.transaction_id,
        Some(root.manifest_entry_count),
        |page| get_pool_transaction_metadata(runtime.pool(), page.key(keyspace)),
        |page, range| {
            objects.push(page.key(keyspace));
            pages.push((page, range));
        },
    )?;
    if checksum64(&manifest_bytes) != root.manifest_checksum
        || root_authentication_digest(ROOT_AUTHENTICATION_MANIFEST_DOMAIN, &manifest_bytes)
            != authentication.manifest_digest
    {
        return Err(FileSystemError::CorruptState {
            reason: "canonical filesystem transaction manifest failed root authentication",
        });
    }
    let indexed = decode_indexed_transaction_manifest(&manifest_bytes)?;
    let manifest = indexed.manifest();
    if manifest.transaction_id != root.transaction_id
        || manifest.generation != root.generation
        || manifest.entries.len() as u64 != root.manifest_entry_count
    {
        return Err(FileSystemError::CorruptState {
            reason: "canonical filesystem transaction manifest does not match its root",
        });
    }
    let pages = VerifiedPages::from_authenticated(manifest_bytes, pages);
    Ok((
        AuthenticatedPredecessor {
            root_code: authentication.authentication_code,
            manifest: indexed,
            pages,
        },
        objects,
    ))
}

// The complete successor key index is the disjoint union of newly checked
// rows and exact retained ranges. Predecessor positions never escape the turn.
#[derive(Default)]
struct SuccessorKeys {
    changed: HashMap<ObjectKey, usize>,
    // Old range start -> (old end, successor range start).
    kept: BTreeMap<usize, (usize, usize)>,
}

impl SuccessorKeys {
    fn retained_position(&self, old: usize) -> Option<usize> {
        let (&start, &(end, new_start)) = self.kept.range(..=old).next_back()?;
        (old < end).then(|| new_start + (old - start))
    }

    fn position(&self, prior: &IndexedTransactionManifest, key: ObjectKey) -> Option<usize> {
        self.changed
            .get(&key)
            .copied()
            .or_else(|| self.retained_position(prior.position(key)?))
    }

    fn displaced_ranges(&self, rows: usize) -> impl Iterator<Item = Range<usize>> + '_ {
        let mut start = 0;
        self.kept
            .iter()
            .map(move |(&kept, &(end, _))| {
                let gap = start..kept;
                start = end;
                gap
            })
            .chain(std::iter::once_with(move || {
                self.kept.last_key_value().map_or(0, |(_, &(end, _))| end)..rows
            }))
    }
}

struct ValidatedSuccessor {
    keys: SuccessorKeys,
    pages: BTreeSet<ObjectKey>,
}

// Check exactly the bytes to be submitted, not arbitrary pre-existing objects.
// Pool batch success then proves exact receipt-backed readback of this batch.
fn validate_staged_runtime_successor(
    batch: &PoolTransactionMetadataBatch<'_>,
    dataset_id: DatasetId,
    draft: &EncodedTransaction,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    predecessor: &AuthenticatedPredecessor,
) -> Result<ValidatedSuccessor> {
    let prior = &predecessor.manifest;
    let authentication = validate_root_authentication_record(root, root_authentication_key)?;
    if root.manifest_checksum != draft.root.manifest_checksum
        || Some(authentication.manifest_digest)
            != draft.root.root_authentication.map(|a| a.manifest_digest)
    {
        return Err(FileSystemError::CorruptState {
            reason: "prepared filesystem root does not match the encoded transaction",
        });
    }
    let keyspace = FilesystemObjectKeyspace::new(dataset_id);

    let superblock_bytes = batch
        .pending
        .get(&keyspace.transaction_superblock(root.transaction_id))
        .ok_or(FileSystemError::CorruptState {
            reason: "staged filesystem transaction superblock is missing",
        })?;
    if checksum64(superblock_bytes) != root.superblock_checksum
        || root_authentication_digest(ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN, superblock_bytes)
            != authentication.superblock_digest
    {
        return Err(FileSystemError::CorruptState {
            reason: "prepared filesystem transaction superblock failed root authentication",
        });
    }
    let superblock = decode_superblock(superblock_bytes)?;
    if superblock.generation != root.generation
        || superblock.next_inode_id != root.next_inode_id
        || superblock.inode_count != root.inode_count
    {
        return Err(FileSystemError::CorruptState {
            reason: "prepared filesystem transaction superblock does not match its root",
        });
    }

    let marker = batch
        .pending
        .get(&keyspace.transaction_manifest(root.transaction_id))
        .ok_or(FileSystemError::CorruptState {
            reason: "staged filesystem transaction manifest is missing",
        })?;
    let mut pages = BTreeSet::new();
    let mut keys = SuccessorKeys::default();
    let mut changed_ranges = Vec::new();
    let mut compared = 0;
    let mismatch = || FileSystemError::CorruptState {
        reason: "prepared filesystem transaction manifest differs from the signed bytes",
    };
    let paged = manifest_pages::visit_pages(
        marker,
        root.transaction_id,
        Some(root.manifest_entry_count),
        |page| {
            Ok(batch
                .pending
                .get(&page.key(keyspace))
                .map(Vec::as_slice)
                .or_else(|| predecessor.pages.get(page)))
        },
        |page, range, bytes| {
            compared = range.end;
            let rows = manifest_pages::row_range(range.clone());
            if draft.manifest.get(range) != Some(bytes) {
                return Err(mismatch());
            }
            let key = page.key(keyspace);
            pages.insert(key);
            if !batch.pending.contains_key(&key) {
                let old = predecessor
                    .pages
                    .row_range(page)
                    .filter(|old| old.len() == rows.len())
                    .ok_or_else(mismatch)?;
                if rows.start == 0 || keys.kept.insert(old.start, (old.end, rows.start)).is_some() {
                    return Err(mismatch());
                }
            } else {
                changed_ranges.push(rows);
            }
            Ok(())
        },
    )?;
    let exact = if paged {
        compared == draft.manifest.len()
    } else {
        marker == &draft.manifest
    };
    if !exact {
        return Err(mismatch());
    }
    let manifest = &draft.rows;
    let inline_rows = (!paged).then_some(0..manifest.entries.len());
    if manifest.transaction_id != root.transaction_id
        || manifest.generation != root.generation
        || manifest.entries.len() as u64 != root.manifest_entry_count
    {
        return Err(FileSystemError::CorruptState {
            reason: "prepared filesystem transaction manifest does not match its root",
        });
    }

    for position in changed_ranges.into_iter().chain(inline_rows).flatten() {
        let entry = &manifest.entries[position];
        let old_position = prior.position(entry.object_key);
        if old_position.and_then(|old| keys.retained_position(old)).is_some() {
            return Err(duplicate_manifest_key());
        }
        match keys.changed.entry(entry.object_key) {
            Entry::Vacant(slot) => {
                slot.insert(position);
            }
            Entry::Occupied(_) => return Err(duplicate_manifest_key()),
        }
        if old_position.map(|old| &prior.manifest().entries[old]) == Some(entry) {
            continue;
        }
        match entry.role {
            TransactionManifestObjectRole::TransactionSuperblock => {
                if entry.object_key != keyspace.transaction_superblock(root.transaction_id)
                    || entry.checksum != root.superblock_checksum
                {
                    return Err(FileSystemError::CorruptState {
                        reason: "prepared manifest superblock entry does not match its root",
                    });
                }
            }
            TransactionManifestObjectRole::TransactionInode
            | TransactionManifestObjectRole::TransactionDirectory
            | TransactionManifestObjectRole::DirectoryPage
            | TransactionManifestObjectRole::TransactionSnapshotCatalogEntry
            | TransactionManifestObjectRole::TransactionExtentMap => {
                let bytes =
                    batch
                        .pending
                        .get(&entry.object_key)
                        .ok_or(FileSystemError::CorruptState {
                            reason: "staged manifest metadata entry is missing",
                        })?;
                if checksum64(bytes) != entry.checksum {
                    return Err(FileSystemError::CorruptState {
                        reason: "prepared manifest metadata entry checksum mismatch",
                    });
                }
            }
            TransactionManifestObjectRole::VersionedContent
            | TransactionManifestObjectRole::VersionedContentChunk => {
                // Changed content was strictly read through current Pool
                // receipts before the transaction objects were prepared.
                // Clean content retains its authenticated prior-root entry.
            }
        }
    }
    Ok(ValidatedSuccessor { keys, pages })
}

#[derive(Debug)]
pub(crate) struct FilesystemStatePublication {
    pub(crate) root: RootCommitRecord,
    pub(crate) inode_writes: BTreeMap<InodeId, ObjectKey>,
    pub(crate) directory_write_ids: BTreeSet<InodeId>,
    pub(crate) extent_map_write_ids: Vec<InodeId>,
    pub(crate) extent_groups: Vec<crate::transaction_extent_map::SelectedGroup>,
    pub(crate) sealed_metadata: Vec<TransactionManifestEntry>,
}

enum CheckpointQueue {
    Replacement(BPlusTreeReclaimQueue),
    Additions(Vec<crate::ReclaimQueueEntry>),
}

// Bytes and write effects belong to one candidate, not to the live queue.
// This value carries no guard; the synchronous caller still holds both.
struct CombinedFilesystemCheckpoint {
    keyspace: FilesystemObjectKeyspace,
    publication: FilesystemStatePublication,
    root_bytes: Vec<u8>,
    unwritten_bytes: u64,
    entries: Vec<(ObjectKey, Vec<u8>)>,
    candidate: CheckpointQueue,
    protected_rollback: bool,
}

impl CombinedFilesystemCheckpoint {
    #[cfg(all(test, target_os = "linux"))]
    fn replacement_queue(&self) -> &BPlusTreeReclaimQueue {
        let CheckpointQueue::Replacement(queue) = &self.candidate else {
            unreachable!("parked fixtures retain a full candidate")
        };
        queue
    }

    fn select(
        self,
        runtime: &mut PoolRuntime,
        queue: &mut BPlusTreeReclaimQueue,
        pending: Option<crate::reclaim_persistence::PendingQueue>,
    ) -> Result<FilesystemStatePublication> {
        let dataset_id = self.keyspace.dataset_id();
        let update = DatasetRootUpdate {
            dataset_id,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: self.publication.root.generation,
            bytes: &self.root_bytes,
            unwritten_bytes: self.unwritten_bytes,
        };
        let reclaim = match &pending {
            Some(crate::reclaim_persistence::PendingQueue::Paged { index, pages }) => {
                Some(tidefs_pool_runtime::FilesystemReclaimQueueUpdate { dataset_id, index, pages })
            }
            Some(crate::reclaim_persistence::PendingQueue::Inline(..)) => {
                return Err(FileSystemError::CorruptState {
                    reason: "combined checkpoint prepared a mutable reclaim queue",
                });
            }
            None => None,
        };
        if self.protected_rollback {
            // Price and seal this dataset's root, queue and metadata on
            // the complete roster. The default singleton's split fallback
            // cannot publish a named filesystem or a mirror.
            runtime.publish_metadata_with_roots_and_reclaim(&[update], reclaim, Some(&self.entries))?;
        } else {
            let combined = runtime.try_publish_combined_filesystem_checkpoint(&update, reclaim, &self.entries)?;
            if std::env::var_os("TIDEFS_QA_ORDERED_SYNC").is_some() {
                eprintln!("QA checkpoint-gate pool_combined={combined}");
            }
            if !combined {
                runtime.publish_filesystem_checkpoint_fallback(&update, reclaim, &self.entries)?;
            }
        }
        match self.candidate {
            CheckpointQueue::Replacement(candidate) => *queue = candidate,
            CheckpointQueue::Additions(edits) => {
                for entry in edits {
                    queue.insert(entry);
                }
            }
        }
        Ok(self.publication)
    }
}

#[cfg(test)]
pub(crate) fn persist_state(
    store: &mut LocalObjectStore,
    state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
) -> Result<()> {
    let _ = persist_state_until_boundary(store, state, root_authentication_key, None)?;
    Ok(())
}

/// Persist a mounted transaction only after every nonempty file-like inode's
/// content is readable through current Pool placement authority.
#[cfg(test)]
pub(crate) fn persist_state_with_pool(
    pool: &mut Pool,
    state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
) -> Result<()> {
    let _ = persist_state_with_pool_until_boundary(pool, state, root_authentication_key, None)?;
    Ok(())
}

/// Persist mounted state under an explicit transaction identity.
///
/// Filesystem generation describes the newest logical state mutation, while
/// transaction id identifies one durable publication in the root-slot ring.
/// A batched commit may therefore need a later transaction id without
/// inventing mutations or changing the generation exposed after recovery.
#[cfg(test)]
pub(crate) fn persist_state_with_pool_at_transaction(
    pool: &mut Pool,
    state: &FileSystemState,
    transaction_id: u64,
    root_authentication_key: RootAuthenticationKey,
) -> Result<()> {
    let _ = persist_state_with_pool_at_transaction_until_boundary(
        pool,
        state,
        transaction_id,
        root_authentication_key,
        None,
    )?;
    Ok(())
}

pub(crate) enum TransactionIdentity {
    /// A snapshot or foreground commit may skip keys left by interrupted staging.
    VacantSnapshotSource(u64),
    VacantRingSuccessor(u64),
    FoldedRingSuccessor(u64, crate::intent_log::FoldedRawIntentPrefix),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckpointPurpose {
    Ordinary,
    SnapshotCreate,
    SnapshotRollback,
}

/// Persist filesystem transaction objects, then publish the authenticated
/// filesystem semantic root together with any staged Pool metadata.
pub(crate) fn persist_state_with_runtime_at_vacant_successor(
    runtime: &mut PoolRuntime,
    state: &FileSystemState,
    transaction_id: u64,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FilesystemStatePublication> {
    persist_state_with_runtime_at_transaction_and_snapshot_rewrites(
            runtime,
            state,
            TransactionIdentity::VacantRingSuccessor(transaction_id),
            root_authentication_key,
            &BTreeMap::new(),
            None,
            None,
            false,
            CheckpointPurpose::Ordinary,
    )
}

/// Persist filesystem state while authorizing exact typed snapshot-root
/// successors for a Pool device-lifecycle transaction.
///
/// Ordinary commits pass no predecessors and continue to fail closed if live
/// snapshot state disagrees with the canonical Pool composition. Device
/// removal/replacement supplies the exact roots authenticated before receipt
/// relocation; only those roots may advance to references containing the new
/// placement-receipt generations.
pub(crate) fn persist_state_with_runtime_at_transaction_and_snapshot_rewrites(
    runtime: &mut PoolRuntime,
    state: &FileSystemState,
    identity: TransactionIdentity,
    root_authentication_key: RootAuthenticationKey,
    expected_snapshot_predecessors: &BTreeMap<DatasetId, tidefs_pool_runtime::SnapshotRoot>,
    mounted_reclaim_queue: Option<&Mutex<BPlusTreeReclaimQueue>>,
    chunk_evidence: Option<&mut PublicationChunkEvidence>,
    retain_reclaim_evidence: bool,
    purpose: CheckpointPurpose,
) -> Result<FilesystemStatePublication> {
    match stage_filesystem_checkpoint(
        runtime, state, identity, root_authentication_key, expected_snapshot_predecessors,
        mounted_reclaim_queue, chunk_evidence, retain_reclaim_evidence, purpose,
        #[cfg(all(test, target_os = "linux"))]
        false,
    )? {
        FilesystemCheckpointOutcome::Published(publication) => Ok(publication),
        FilesystemCheckpointOutcome::Staged { checkpoint, mut queue } => {
            let CheckpointQueue::Replacement(candidate) = &checkpoint.candidate else {
                unreachable!("ordinary overlays are selected under the original guard")
            };
            let pending = crate::reclaim_persistence::pending_checkpoint(runtime, checkpoint.keyspace, candidate)?;
            checkpoint.select(runtime, &mut queue, pending)
        }
    }
}

enum FilesystemCheckpointOutcome<'q> {
    Published(FilesystemStatePublication),
    Staged {
        checkpoint: CombinedFilesystemCheckpoint,
        // Synchronous callers retain the same queue exclusion through
        // readback and selection. It is not part of the owned candidate.
        queue: MutexGuard<'q, BPlusTreeReclaimQueue>,
    },
}

fn stage_filesystem_checkpoint<'q>(
    runtime: &mut PoolRuntime,
    state: &FileSystemState,
    identity: TransactionIdentity,
    root_authentication_key: RootAuthenticationKey,
    expected_snapshot_predecessors: &BTreeMap<DatasetId, tidefs_pool_runtime::SnapshotRoot>,
    mounted_reclaim_queue: Option<&'q Mutex<BPlusTreeReclaimQueue>>,
    chunk_evidence: Option<&mut PublicationChunkEvidence>,
    retain_reclaim_evidence: bool,
    purpose: CheckpointPurpose,
    #[cfg(all(test, target_os = "linux"))] capture_combined: bool,
) -> Result<FilesystemCheckpointOutcome<'q>> {
    let protect_snapshot_append = purpose == CheckpointPurpose::SnapshotCreate;
    let source_dataset_id = state.dataset_id();
    if !matches!(identity, TransactionIdentity::FoldedRingSuccessor(..))
        && runtime.pool().raw_primary_store()
            .filesystem_intent_authority(*source_dataset_id.as_bytes()).is_some()
    {
        return Err(FileSystemError::CorruptState {
            reason: "a generic filesystem checkpoint cannot move a held raw intent base",
        });
    }
    let pack_extent_maps = purpose == CheckpointPurpose::Ordinary
        && matches!(identity, TransactionIdentity::VacantRingSuccessor(_))
        && mounted_reclaim_queue.is_some()
        && source_dataset_id == tidefs_pool_runtime::ROOT_DATASET_ID
        && expected_snapshot_predecessors.is_empty()
        && crate::checkpoint_retirement_enabled(runtime.pool())
        && runtime.can_protect_ordinary_root();
    let (prior, mut obsolete) =
        load_authenticated_runtime_manifest(runtime, source_dataset_id, root_authentication_key)?;
    let (
        PreparedFilesystemTransaction {
            signed,
            successor_keys,
            writes,
            sealed_metadata,
            page_keys,
            ..
        },
        entries,
    ) = stage_state_with_pool_at_transaction(
        runtime.pool(),
        state,
        identity,
        root_authentication_key,
        Some(&prior),
        chunk_evidence,
        retain_reclaim_evidence,
        pack_extent_maps,
    )?;
    let successor_keys = successor_keys.ok_or(FileSystemError::CorruptState {
        reason: "mounted successor was sealed without a validated manifest",
    })?;
    let bytes = encode_root_commit(&signed);
    let mut snapshot_roots = Vec::new();
    let mut consumed_snapshot_predecessors = BTreeSet::new();
    for record in state
        .snapshots
        .values()
        .filter(|record| crate::snapshot::snapshot_record_retains_data(record))
    {
        let snapshot_dataset_id =
            crate::snapshot::snapshot_record_dataset_id_for_dataset(record, source_dataset_id);
        let root =
            crate::snapshot::snapshot_record_typed_root_for_dataset(record, source_dataset_id)?;
        if runtime.dataset_root(snapshot_dataset_id).is_some() {
            let stored = runtime.load_snapshot_root(snapshot_dataset_id)?;
            if stored != root {
                if expected_snapshot_predecessors.get(&snapshot_dataset_id) != Some(&stored) {
                    return Err(FileSystemError::CorruptState {
                        reason:
                            "canonical Pool snapshot root differs from filesystem snapshot state",
                    });
                }
                consumed_snapshot_predecessors.insert(snapshot_dataset_id);
                snapshot_roots.push((snapshot_dataset_id, root.snapshot_generation, root.encode()));
            } else if expected_snapshot_predecessors.contains_key(&snapshot_dataset_id) {
                return Err(FileSystemError::CorruptState {
                    reason: "device lifecycle snapshot predecessor did not advance",
                });
            }
        } else {
            if expected_snapshot_predecessors.contains_key(&snapshot_dataset_id) {
                return Err(FileSystemError::CorruptState {
                    reason: "device lifecycle snapshot predecessor is missing",
                });
            }
            snapshot_roots.push((snapshot_dataset_id, root.snapshot_generation, root.encode()));
        }
    }
    if consumed_snapshot_predecessors.len() != expected_snapshot_predecessors.len() {
        return Err(FileSystemError::CorruptState {
            reason: "device lifecycle snapshot predecessor is not retained by filesystem state",
        });
    }
    // A verified, unchanged snapshot is inherited by the Pool root. Only
    // a snapshot installation or rewrite needs the multi-root path.
    let unchanged_snapshot_roots = expected_snapshot_predecessors.is_empty()
        && snapshot_roots.is_empty()
        && mounted_reclaim_queue.is_some();
    let try_combined = !protect_snapshot_append
        && unchanged_snapshot_roots
        && source_dataset_id == tidefs_pool_runtime::ROOT_DATASET_ID
        && crate::checkpoint_retirement_enabled(runtime.pool())
        && runtime.can_protect_ordinary_root();
    let try_protected_rollback = purpose == CheckpointPurpose::SnapshotRollback
        && unchanged_snapshot_roots
        && !try_combined
        && crate::canonical_reclaim_evidence_enabled(runtime.pool())
        && runtime.can_protect_coupled_raw_root();
    #[cfg(all(test, target_os = "linux"))]
    if capture_combined && !try_combined {
        return Err(FileSystemError::Unsupported {
            operation: "park mounted sync",
            reason: "not a combined filesystem checkpoint",
        });
    }
    if protect_snapshot_append || try_combined || try_protected_rollback {
        maybe_inject_sync_failure_after_boundary(
            runtime.pool().raw_primary_store(),
            FilesystemCommitBoundary::TransactionObjectsWritten,
        )?;
    } else {
        persist_staged_transaction_metadata(runtime.pool_mut(), &entries)?;
    }
    let mut updates = Vec::with_capacity(snapshot_roots.len().saturating_add(1));
    updates.push(DatasetRootUpdate {
        dataset_id: source_dataset_id,
        kind: DatasetRootKind::Filesystem,
        semantic_generation: signed.generation,
        bytes: &bytes,
        unwritten_bytes: state.space_accounting.counters().reserved_bytes,
    });
    updates.extend(snapshot_roots.iter().map(
        |(dataset_id, semantic_generation, snapshot_bytes)| DatasetRootUpdate {
            dataset_id: *dataset_id,
            kind: DatasetRootKind::Snapshot,
            semantic_generation: *semantic_generation,
            bytes: snapshot_bytes,
            unwritten_bytes: 0,
        },
    ));
    let reclaim = if let Some(queue) = mounted_reclaim_queue {
        let keyspace = FilesystemObjectKeyspace::new(source_dataset_id);
        // Pages still referenced by the successor are not obsolete. A
        // retained snapshot can also protect a page dropped here.
        obsolete.retain(|key| !page_keys.contains(key));
        obsolete.extend(superseded_transaction_metadata(
            &prior.manifest,
            &successor_keys,
        ));
        if crate::canonical_reclaim_evidence_enabled(runtime.pool()) {
            let prior = runtime.dataset_root(source_dataset_id).ok_or(
                FileSystemError::CorruptState { reason: "mounted filesystem lacks its typed root" },
            )?;
            obsolete.push(prior.object_key);
        }
        let row = |key: &ObjectKey| crate::ReclaimQueueEntry::new(
            crate::ReclaimObjectKey(*key.as_bytes()),
            -1,
            crate::ReclaimQueueFamily::FilesystemMetadata,
        );
        let enqueue = |queue: &mut BPlusTreeReclaimQueue| {
            for key in &obsolete {
                queue.insert(row(key));
            }
        };
        let mut queue = queue.lock().unwrap();
        const QUEUE_BYTES: usize = 64 * 1024;
        const NEW_ENTRIES: usize = 256;
        let observe = std::env::var_os("TIDEFS_QA_ORDERED_SYNC").is_some();
        let ordinary_overlay = try_combined && purpose == CheckpointPurpose::Ordinary
            && !(observe && std::env::var_os("TIDEFS_QA_NO_RECLAIM_OVERLAY").is_some());
        #[cfg(all(test, target_os = "linux"))]
        let ordinary_overlay = ordinary_overlay && !capture_combined;
        if ordinary_overlay && obsolete.len() <= NEW_ENTRIES {
            let mut edits: Vec<_> = obsolete.iter().map(row).collect();
            edits.sort_unstable_by_key(|entry| entry.object_key);
            edits.dedup_by_key(|entry| entry.object_key);
            let pending = crate::reclaim_persistence::pending_checkpoint_overlay(
                runtime, keyspace, &queue, &edits, QUEUE_BYTES,
            )?;
            if observe {
                let (index_bytes, page_bytes, pages) = match &pending {
                    Some(Some(crate::reclaim_persistence::PendingQueue::Paged { index, pages })) =>
                        (index.len(), pages.iter().map(|(_, p)| p.len()).sum::<usize>(), pages.len()),
                    _ => (0, 0, 0),
                };
                eprintln!("QA checkpoint-gate overlay=true queue_bytes={} queue_limit={QUEUE_BYTES} fits={} edits={} index_bytes={index_bytes} rewritten_bytes={page_bytes} rewritten_pages={pages}",
                    queue.encoded_len(), pending.is_some(), edits.len());
            }
            if std::env::var_os("TIDEFS_QA_OVERLAY_RECORD").is_some() {
                if let Some(Some(crate::reclaim_persistence::PendingQueue::Paged { index, .. })) = &pending {
                    let mut delta = String::new();
                    use std::fmt::Write as _;
                    for row in &edits {
                        for b in row.encode() {
                            write!(&mut delta, "{b:02x}").unwrap();
                        }
                    }
                    eprintln!("QA overlay plan index={} edits={delta}", blake3::hash(index));
                }
            }
            if let Some(pending) = pending {
                let checkpoint = CombinedFilesystemCheckpoint {
                    keyspace,
                    publication: FilesystemStatePublication {
                        root: signed,
                        inode_writes: writes.inodes,
                        directory_write_ids: writes.directories,
                        extent_map_write_ids: writes.extent_maps,
                        extent_groups: writes.extent_groups,
                        sealed_metadata,
                    },
                    unwritten_bytes: updates[0].unwritten_bytes,
                    root_bytes: bytes,
                    entries,
                    candidate: CheckpointQueue::Additions(edits),
                    protected_rollback: false,
                };
                return checkpoint.select(runtime, &mut queue, pending)
                    .map(FilesystemCheckpointOutcome::Published);
            }
        }
        if try_combined || try_protected_rollback {
            // Bound the tentative queue copy and encoding separately from
            // Pool append credit. The predecessor queue remains untouched
            // unless the new checkpoint was selected.
            let fits = queue.encoded_len() <= QUEUE_BYTES && obsolete.len() <= NEW_ENTRIES;
            if observe && !ordinary_overlay {
                eprintln!("QA checkpoint-gate overlay=false queue_bytes={} queue_limit={QUEUE_BYTES} fits={fits}", queue.encoded_len());
            }
            if !ordinary_overlay && fits {
                let mut candidate = queue.clone();
                enqueue(&mut candidate);
                let with_payload = if purpose == CheckpointPurpose::SnapshotRollback {
                    // Rollback replaces payload without going through unlink or
                    // overwrite. Use only old payload keys absent from the successor.
                    let room = NEW_ENTRIES - obsolete.len();
                    rollback_payload_queue(
                        &candidate,
                        &prior.manifest,
                        &successor_keys,
                        room,
                        QUEUE_BYTES,
                    )
                } else {
                    None
                };
                if try_combined || with_payload.is_some() {
                    let checkpoint = CombinedFilesystemCheckpoint {
                        keyspace,
                        publication: FilesystemStatePublication {
                            root: signed,
                            inode_writes: writes.inodes,
                            directory_write_ids: writes.directories,
                            extent_map_write_ids: writes.extent_maps,
                            extent_groups: writes.extent_groups,
                            sealed_metadata,
                        },
                        unwritten_bytes: updates[0].unwritten_bytes,
                        root_bytes: bytes,
                        entries,
                        candidate: CheckpointQueue::Replacement(with_payload.unwrap_or(candidate)),
                        protected_rollback: try_protected_rollback,
                    };
                    return Ok(FilesystemCheckpointOutcome::Staged { checkpoint, queue });
                }
            }
            #[cfg(all(test, target_os = "linux"))]
            if capture_combined {
                return Err(FileSystemError::Unsupported {
                    operation: "park mounted sync",
                    reason: "combined filesystem queue exceeds the staging bound",
                });
            }
            // No bounded candidate to couple. Keep the existing metadata
            // path without adding partial rollback payload debt.
            runtime.pool_mut().put_prepublication_metadata_batch(&entries)?;
        }
        enqueue(&mut queue);
        // The predecessor can still be selected if publication fails. Its
        // authenticated manifest protects these queued candidates until then.
        if protect_snapshot_append || crate::canonical_reclaim_evidence_enabled(runtime.pool()) {
            crate::reclaim_persistence::pending_checkpoint(runtime, keyspace, &queue)?
        } else {
            crate::reclaim_persistence::pending(runtime, keyspace, &queue)?
        }
    } else {
        None
    };
    let reclaim = match &reclaim {
        Some(crate::reclaim_persistence::PendingQueue::Inline(key, bytes)) => {
            runtime.pool_mut().put(DeviceIoClass::Data, *key, bytes)?;
            None
        }
        Some(crate::reclaim_persistence::PendingQueue::Paged { index, pages }) => {
            Some(tidefs_pool_runtime::FilesystemReclaimQueueUpdate {
                dataset_id: source_dataset_id, index, pages,
            })
        }
        None => None,
    };
    runtime.publish_metadata_with_roots_and_reclaim(
        &updates, reclaim, protect_snapshot_append.then_some(entries.as_slice()),
    )?;
    Ok(FilesystemCheckpointOutcome::Published(FilesystemStatePublication {
        root: signed,
        inode_writes: writes.inodes,
        directory_write_ids: writes.directories,
        extent_map_write_ids: writes.extent_maps,
        extent_groups: writes.extent_groups,
        sealed_metadata,
    }))
}

/// Only immutable transaction metadata is admitted here. The consumer must
/// subtract current and retained snapshot roots again before handing it off.
fn superseded_transaction_metadata<'a>(
    old: &'a IndexedTransactionManifest,
    next: &'a SuccessorKeys,
) -> impl Iterator<Item = ObjectKey> + 'a {
    let rows = &old.manifest().entries;
    next.displaced_ranges(rows.len())
        .flat_map(move |range| &rows[range])
        .filter_map(move |entry| match entry.role {
            TransactionManifestObjectRole::VersionedContent
            | TransactionManifestObjectRole::VersionedContentChunk => None,
            _ => (!next.changed.contains_key(&entry.object_key)).then_some(entry.object_key),
        })
}

/// Only add a complete payload difference that fits this checkpoint. The
/// consumer still checks all retained roots before retiring any payload.
fn rollback_payload_queue(
    metadata_only: &BPlusTreeReclaimQueue,
    old: &IndexedTransactionManifest,
    next: &SuccessorKeys,
    room: usize,
    byte_limit: usize,
) -> Option<BPlusTreeReclaimQueue> {
    use TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
    let rows = &old.manifest().entries;
    let additions: Vec<_> = next.displaced_ranges(rows.len())
        .flat_map(|range| &rows[range])
        .filter(|entry| matches!(entry.role, VersionedContent | VersionedContentChunk))
        .filter(|entry| !next.changed.contains_key(&entry.object_key))
        .map(|entry| crate::ReclaimObjectKey(*entry.object_key.as_bytes()))
        .filter(|key| !metadata_only.contains(key))
        .take(room + 1)
        .collect();
    if additions.is_empty() || additions.len() > room {
        return None;
    }
    let mut candidate = metadata_only.clone();
    for key in additions {
        candidate.insert(crate::ReclaimQueueEntry::new(
            key,
            -1,
            crate::ReclaimQueueFamily::Extent,
        ));
    }
    (candidate.encoded_len() <= byte_limit).then_some(candidate)
}

/// Encode the initial transaction and find vacant keys without writing.
/// The Pool runtime publishes these immutable objects before it selects the
/// new catalog entry and semantic root. An interrupted attempt may have left
/// occupied keys, including on the first mount of a new Pool.
pub(crate) fn stage_initial_filesystem_transaction(
    pool: &Pool,
    state: &FileSystemState,
    transaction_id: u64,
    root_authentication_key: RootAuthenticationKey,
) -> Result<(RootCommitRecord, Vec<(ObjectKey, Vec<u8>)>)> {
    let (prepared, entries) = stage_state_with_pool_at_transaction(
        pool,
        state,
        TransactionIdentity::VacantRingSuccessor(transaction_id),
        root_authentication_key,
        None,
        None,
        false,
        false,
    )?;
    maybe_inject_sync_failure_after_boundary(
        pool.raw_primary_store(),
        FilesystemCommitBoundary::TransactionObjectsWritten,
    )?;
    Ok((prepared.signed, entries))
}

/// Prepare a new snapshot source without using an occupied transaction.
pub(crate) fn prepare_vacant_snapshot_transaction(
    pool: &mut Pool,
    state: &FileSystemState,
    floor: u64,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RootCommitRecord> {
    prepare_state_with_pool_at_transaction_inner(
        pool,
        state,
        TransactionIdentity::VacantSnapshotSource(floor),
        root_authentication_key,
        None,
        None,
        false,
    )
    .map(|prepared| prepared.signed)
}

#[derive(Default)]
struct TransactionMetadataWrites {
    inodes: BTreeMap<InodeId, ObjectKey>,
    directories: BTreeSet<InodeId>,
    extent_maps: Vec<InodeId>,
    extent_groups: Vec<crate::transaction_extent_map::SelectedGroup>,
}

// The staged transaction stays private until its exact objects are sealed.
// A cold caller without an authenticated predecessor needs only its signed root.
struct PreparedFilesystemTransaction {
    signed: RootCommitRecord,
    successor_keys: Option<SuccessorKeys>,
    #[cfg(test)]
    manifest_rows: TransactionManifestRecord,
    writes: TransactionMetadataWrites,
    sealed_metadata: Vec<TransactionManifestEntry>,
    page_keys: BTreeSet<ObjectKey>,
}

fn prepare_state_with_pool_at_transaction_inner(
    pool: &mut Pool,
    state: &FileSystemState,
    identity: TransactionIdentity,
    root_authentication_key: RootAuthenticationKey,
    prior: Option<&AuthenticatedPredecessor>,
    chunk_evidence: Option<&mut PublicationChunkEvidence>,
    retain_reclaim_evidence: bool,
) -> Result<PreparedFilesystemTransaction> {
    let (prepared, entries) = stage_state_with_pool_at_transaction(
        pool,
        state,
        identity,
        root_authentication_key,
        prior,
        chunk_evidence,
        retain_reclaim_evidence,
        false,
    )?;
    persist_staged_transaction_metadata(pool, &entries)?;
    Ok(prepared)
}

fn persist_staged_transaction_metadata(
    pool: &mut Pool,
    entries: &[(ObjectKey, Vec<u8>)],
) -> Result<()> {
    maybe_inject_sync_failure_after_boundary(
        pool.raw_primary_store(),
        FilesystemCommitBoundary::TransactionObjectsWritten,
    )?;
    pool.put_prepublication_metadata_batch(entries)?;
    Ok(())
}

fn stage_state_with_pool_at_transaction(
    pool: &Pool,
    state: &FileSystemState,
    identity: TransactionIdentity,
    root_authentication_key: RootAuthenticationKey,
    prior: Option<&AuthenticatedPredecessor>,
    chunk_evidence: Option<&mut PublicationChunkEvidence>,
    retain_reclaim_evidence: bool,
    pack_extent_maps: bool,
) -> Result<(PreparedFilesystemTransaction, Vec<(ObjectKey, Vec<u8>)>)> {
    let minimum = state.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID);
    let (mut transaction_id, stride, fold) = match identity {
        TransactionIdentity::VacantSnapshotSource(floor) => (floor.max(minimum), 1, None),
        TransactionIdentity::VacantRingSuccessor(id) => (id, FILESYSTEM_ROOT_SLOT_COUNT, None),
        TransactionIdentity::FoldedRingSuccessor(id, fold) => (id, FILESYSTEM_ROOT_SLOT_COUNT, Some(fold)),
    };
    let coverage = fold.map(|fold| {
        let prior = prior.ok_or(FileSystemError::CorruptState {
            reason: "raw intent fold requires an authenticated predecessor",
        })?;
        fold.authenticate_for_signing(pool.raw_primary_store(), state.dataset_id(), prior.root_code.as_bytes32())
    }).transpose()?;
    if transaction_id < minimum {
        return Err(FileSystemError::CorruptState {
            reason: "mounted transaction id precedes filesystem state generation",
        });
    }
    let keyspace = FilesystemObjectKeyspace::new(state.dataset_id());
    let prior_index = prior.map(|prior| &prior.manifest);
    let mut chunk_evidence = chunk_evidence;
    loop {
        let mut batch = PoolTransactionMetadataBatch::new(pool);
        // Each candidate transaction owns its own write set. A vacant-key
        // retry discards both the encoded batch and its notes.
        let mut writes = TransactionMetadataWrites::default();
        let prior_pages = prior.map(|prior| &prior.pages);
        let mut draft = persist_transaction_objects_impl(
            &mut batch,
            state,
            transaction_id,
            ManifestContent::Receipts {
                pool,
                chunk_evidence: chunk_evidence.as_deref_mut(),
            },
            keyspace,
            prior_index,
            None,
            prior_index.is_some().then_some(&mut writes),
            prior_pages,
            pack_extent_maps,
        )?;
        // An occupied transaction-keyed manifest page also forces a new
        // number. An extent page, in contrast, is independent of that number.
        if !batch.transaction_keys_are_vacant()? {
            transaction_id =
                transaction_id
                    .checked_add(stride)
                    .ok_or(FileSystemError::CorruptState {
                        reason: "vacant filesystem transaction id space is exhausted",
                    })?;
            continue;
        }
        if let Some(coverage) = coverage {
            let authentication = draft.root.root_authentication.as_mut().ok_or(FileSystemError::CorruptState {
                reason: "raw intent fold cannot publish an unsigned root",
            })?;
            authentication.intent_coverage = coverage;
        }
        let signed = sign_root_commit(&draft.root, root_authentication_key)?;
        let validated = prior
            .map(|prior| {
                validate_staged_runtime_successor(
                    &batch,
                    state.dataset_id(),
                    &draft,
                    &signed,
                    root_authentication_key,
                    prior,
                )
            })
            .transpose()?;
        let sealed_metadata = if let Some(validated) = validated.as_ref().filter(|_| retain_reclaim_evidence) {
            // Do not seed an inherited edge from its manifest checksum. A
            // receipt for some bytes is not evidence that these exact bytes
            // were staged and validated by this transaction.
            let prior = prior_index.expect("successor validation requires an authenticated predecessor");
            let mut matching: Vec<_> = batch.pending.iter().filter_map(|(&key, bytes)| {
                let pos = validated.keys.position(prior, key)?;
                let entry = &draft.rows.entries[pos];
                (checksum64(bytes) == entry.checksum).then_some(pos)
            }).collect();
            matching.sort_unstable();
            matching.into_iter().map(|pos| draft.rows.entries[pos].clone()).collect()
        } else {
            Vec::new()
        };
        let (successor_keys, page_keys) = validated.map_or_else(
            || (None, BTreeSet::new()),
            |ValidatedSuccessor { keys, pages }| (Some(keys), pages),
        );
        return Ok((
            PreparedFilesystemTransaction {
                signed,
                successor_keys,
                #[cfg(test)]
                manifest_rows: draft.rows,
                writes,
                sealed_metadata,
                page_keys,
            },
            batch.into_entries(),
        ));
    }
}

#[cfg(test)]
pub(crate) fn persist_state_with_pool_until_boundary(
    pool: &mut Pool,
    state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
    stop_after: Option<FilesystemCommitBoundary>,
) -> Result<FilesystemCommitBoundary> {
    let transaction_id = state.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID);
    persist_state_with_pool_at_transaction_until_boundary(
        pool,
        state,
        transaction_id,
        root_authentication_key,
        stop_after,
    )
}

#[cfg(test)]
pub(crate) fn persist_state_with_pool_at_transaction_until_boundary(
    pool: &mut Pool,
    state: &FileSystemState,
    transaction_id: u64,
    root_authentication_key: RootAuthenticationKey,
    stop_after: Option<FilesystemCommitBoundary>,
) -> Result<FilesystemCommitBoundary> {
    if transaction_id < state.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID) {
        return Err(FileSystemError::CorruptState {
            reason: "mounted transaction id precedes filesystem state generation",
        });
    }
    // This compatibility path writes to the raw store directly. Complete
    // all content reads before borrowing that mutable writer.
    let keyspace = FilesystemObjectKeyspace::new(state.dataset_id());
    let content_entries = state
        .inodes
        .values()
        .filter(|inode| inode.is_file_like())
        .map(|inode| {
            let entries =
                checked_pool_content_manifest_entries(pool, inode, keyspace, None, None, None)?;
            Ok((inode.inode_id, entries))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let draft = persist_transaction_objects_impl(
        pool.raw_primary_store_mut(),
        state,
        transaction_id,
        ManifestContent::Prevalidated(&content_entries),
        keyspace,
        None,
        None,
        None,
        None,
        false,
    )?;
    if stop_after == Some(FilesystemCommitBoundary::TransactionObjectsWritten) {
        return Ok(FilesystemCommitBoundary::TransactionObjectsWritten);
    }
    sync_pool_after_commit_boundary(pool, FilesystemCommitBoundary::TransactionObjectsWritten)
        .map_err(FileSystemError::from)?;
    if stop_after == Some(FilesystemCommitBoundary::TransactionObjectsSynced) {
        return Ok(FilesystemCommitBoundary::TransactionObjectsSynced);
    }
    publish_root_commit(pool.raw_primary_store_mut(), &draft.root, root_authentication_key)?;
    if stop_after == Some(FilesystemCommitBoundary::RootCommitWritten) {
        return Ok(FilesystemCommitBoundary::RootCommitWritten);
    }
    sync_pool_after_commit_boundary(pool, FilesystemCommitBoundary::RootCommitWritten).map_err(
        |source| FileSystemError::PublishOutcomeUncertain {
            completed_boundary: FilesystemCommitBoundary::RootCommitWritten,
            recovery_expectation: CrashRecoveryExpectation::OldOrNewCommittedRoot,
            live_state_reconciled: true,
            source,
        },
    )?;
    Ok(FilesystemCommitBoundary::RootCommitSynced)
}

#[cfg(test)]
pub(crate) fn persist_state_until_boundary(
    store: &mut LocalObjectStore,
    state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
    stop_after: Option<FilesystemCommitBoundary>,
) -> Result<FilesystemCommitBoundary> {
    let transaction_id = state.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID);
    let root = persist_transaction_objects(store, state, transaction_id)?;
    if stop_after == Some(FilesystemCommitBoundary::TransactionObjectsWritten) {
        return Ok(FilesystemCommitBoundary::TransactionObjectsWritten);
    }
    sync_store_after_commit_boundary(store, FilesystemCommitBoundary::TransactionObjectsWritten)
        .map_err(FileSystemError::from)?;
    if stop_after == Some(FilesystemCommitBoundary::TransactionObjectsSynced) {
        return Ok(FilesystemCommitBoundary::TransactionObjectsSynced);
    }
    publish_root_commit(store, &root, root_authentication_key)?;
    if stop_after == Some(FilesystemCommitBoundary::RootCommitWritten) {
        return Ok(FilesystemCommitBoundary::RootCommitWritten);
    }
    sync_store_after_commit_boundary(store, FilesystemCommitBoundary::RootCommitWritten).map_err(
        |source| FileSystemError::PublishOutcomeUncertain {
            completed_boundary: FilesystemCommitBoundary::RootCommitWritten,
            recovery_expectation: CrashRecoveryExpectation::OldOrNewCommittedRoot,
            live_state_reconciled: true,
            source,
        },
    )?;
    Ok(FilesystemCommitBoundary::RootCommitSynced)
}

#[cfg(test)]
pub(crate) fn sync_store_after_commit_boundary(
    store: &mut LocalObjectStore,
    boundary: FilesystemCommitBoundary,
) -> std::result::Result<(), StoreError> {
    maybe_inject_sync_failure_after_boundary(store, boundary)?;
    store.sync_all()
}

#[cfg(test)]
fn sync_pool_after_commit_boundary(
    pool: &mut Pool,
    boundary: FilesystemCommitBoundary,
) -> std::result::Result<(), StoreError> {
    maybe_inject_sync_failure_after_boundary(pool.raw_primary_store(), boundary)?;
    pool.sync_all()
}

#[cfg(not(test))]
pub(crate) fn maybe_inject_sync_failure_after_boundary(
    _store: &LocalObjectStore,
    _boundary: FilesystemCommitBoundary,
) -> std::result::Result<(), StoreError> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    static TEST_SYNC_FAILURE_AFTER_BOUNDARY: std::cell::Cell<Option<(FilesystemCommitBoundary, u32)>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn inject_next_sync_failure_after_boundary(boundary: FilesystemCommitBoundary) {
    inject_nth_sync_failure_after_boundary(boundary, 1);
}

#[cfg(test)]
pub(crate) fn inject_nth_sync_failure_after_boundary(boundary: FilesystemCommitBoundary, occurrence: u32) {
    assert!(occurrence > 0);
    TEST_SYNC_FAILURE_AFTER_BOUNDARY.with(|failure| failure.set(Some((boundary, occurrence))));
}

#[cfg(test)]
pub(crate) fn maybe_inject_sync_failure_after_boundary(
    store: &LocalObjectStore,
    boundary: FilesystemCommitBoundary,
) -> std::result::Result<(), StoreError> {
    let should_fail = TEST_SYNC_FAILURE_AFTER_BOUNDARY.with(|failure| {
        match failure.get() {
            Some((expected, count)) if expected == boundary => {
                failure.set((count > 1).then_some((expected, count - 1)));
                count == 1
            }
            _ => false,
        }
    });
    if should_fail {
        return Err(StoreError::Io {
            operation: "sync_all",
            path: store.root().join("<injected filesystem sync failure>"),
            source: std::io::Error::other("injected filesystem sync failure"),
        });
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn ensure_versioned_content_object(
    store: &mut LocalObjectStore,
    inode: &InodeRecord,
    compression_policy: &ContentCompressionPolicy,
) -> Result<()> {
    let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    if store.get(content_key)?.is_some() {
        return Ok(());
    }
    if inode.size == 0 {
        return Ok(());
    }
    let content = read_content_from_store(store, inode.inode_id, inode, None)?;
    write_chunked_content(
        false,
        store,
        inode,
        &content,
        &mut DedupIndex::new(),
        #[cfg(feature = "quorum-write")]
        None,
        compression_policy,
    )
}

/// Validate that mounted content is complete and readable through the Pool
/// authority that published its placement receipts.
///
/// Data-only durability paths call this after draining buffered writes. They
/// must not reconstruct receipt-backed content in the raw primary metadata
/// store when the Pool already owns the current logical objects.
pub(crate) fn validate_versioned_content_with_pool_in_keyspace(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    let _ = MountedContentReadAuthority::for_dataset(pool, keyspace.dataset_id())
        .read_all(inode.inode_id, inode)?;
    Ok(())
}

pub(crate) fn transaction_manifest_entries_for_existing_content(
    store: &LocalObjectStore,
    inode: &InodeRecord,
) -> Result<Vec<TransactionManifestEntry>> {
    transaction_manifest_entries_for_content(store, inode, true)
}

pub(crate) fn transaction_manifest_entries_for_content(
    store: &LocalObjectStore,
    inode: &InodeRecord,
    verify_chunk_payloads: bool,
) -> Result<Vec<TransactionManifestEntry>> {
    let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let Some(content_bytes) = store.get(content_key)? else {
        if inode.size == 0 {
            return Ok(Vec::new());
        }
        return Err(FileSystemError::CorruptState {
            reason: "transaction manifest validation expected a missing content object",
        });
    };
    let layout = decode_content_layout(&content_bytes)?;
    validate_content_layout(inode.inode_id, inode, &layout)?;

    let mut entries = vec![TransactionManifestEntry {
        role: TransactionManifestObjectRole::VersionedContent,
        object_key: content_key,
        checksum: checksum64(&content_bytes),
    }];
    if let ContentLayout::Chunked(manifest) = layout {
        for chunk_ref in &manifest.chunks {
            // Hole (sparse) chunks have no backing object-store data.
            if chunk_ref.is_hole() {
                continue;
            }
            let object_key = content_chunk_object_key_for_version(
                manifest.inode_id,
                chunk_ref.data_version,
                chunk_ref.chunk_index,
            );
            if verify_chunk_payloads {
                // Check stored bytes to determine if this is a dedup redirect.
                // For dedup-resolved chunks the canonical data carries a
                // different chunk_index, inode_id, and data_version than the
                // redirect reference (#841). The checksum validation in
                // read_content_chunk_from_store already ensures data integrity;
                // only verify chunk_index for non-dedup chunks.
                let stored_bytes = store
                    .get(object_key)?
                    .ok_or(FileSystemError::CorruptState {
                        reason: "transaction manifest references a missing content chunk",
                    })?;
                let is_dedup = crate::encoding::is_dedup_redirect(&stored_bytes);
                let chunk =
                    read_content_chunk_from_store(store, manifest.inode_id, chunk_ref, None)?;
                if !is_dedup && chunk.chunk_index != chunk_ref.chunk_index {
                    return Err(FileSystemError::CorruptState {
                        reason: "content chunk does not match manifest",
                    });
                }
            } else if !store.contains_key(object_key) {
                return Err(FileSystemError::CorruptState {
                    reason: "transaction manifest references a missing content chunk",
                });
            }
            entries.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::VersionedContentChunk,
                object_key,
                checksum: chunk_ref.checksum,
            });
        }
    }
    Ok(entries)
}

/// Build mounted committed-root entries from strict, current Pool reads.
/// Receiptless raw-primary bytes cannot satisfy this boundary.
pub(crate) fn transaction_manifest_entries_for_pool_content_in_keyspace(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    workers: &ContentVerificationWorkers,
) -> Result<Vec<TransactionManifestEntry>> {
    checked_pool_content_manifest_entries(pool, inode, keyspace, None, None, Some(workers))
}

fn checked_pool_content_manifest_entries(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    prior_manifest: Option<&IndexedTransactionManifest>,
    mut chunk_evidence: Option<&mut PublicationChunkEvidence>,
    recovery_workers: Option<&ContentVerificationWorkers>,
) -> Result<Vec<TransactionManifestEntry>> {
    if inode.size == 0 {
        return Ok(Vec::new());
    }

    let authority = MountedContentReadAuthority::for_dataset(pool, keyspace.dataset_id());
    let logical_content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let content_key = keyspace.scope(logical_content_key);
    let (content_bytes, _receipt) = authority.read_current_object(logical_content_key)?.ok_or(
        FileSystemError::ReceiptAuthorityMissing {
            object_key: content_key,
            expected_generation: 0,
        },
    )?;
    let layout = decode_content_layout(&content_bytes)?;
    validate_content_layout(inode.inode_id, inode, &layout)?;

    let mut entries = vec![TransactionManifestEntry {
        role: TransactionManifestObjectRole::VersionedContent,
        object_key: content_key,
        checksum: checksum64(&content_bytes),
    }];
    if let ContentLayout::Chunked(manifest) = layout {
        if let Some(workers) = recovery_workers {
            authority.verify_recovered_chunks(&manifest, workers)?;
        }
        for chunk_ref in &manifest.chunks {
            if chunk_ref.is_hole() {
                continue;
            }
            let entry = TransactionManifestEntry {
                role: TransactionManifestObjectRole::VersionedContentChunk,
                object_key: keyspace.content_chunk(
                    manifest.inode_id,
                    chunk_ref.data_version,
                    chunk_ref.chunk_index,
                ),
                checksum: chunk_ref.checksum,
            };
            if let Some(evidence) = chunk_evidence.as_deref_mut() {
                let retained = prior_manifest
                    .and_then(|prior| prior.entry(entry.object_key)) == Some(&entry);
                evidence.verify(&authority, manifest.inode_id, chunk_ref, retained)?;
            } else if recovery_workers.is_none() {
                authority.read_chunk(manifest.inode_id, chunk_ref)?;
            }
            entries.push(entry);
        }
    }
    Ok(entries)
}

#[cfg(test)]
pub(crate) fn persist_transaction_objects(
    store: &mut LocalObjectStore,
    state: &FileSystemState,
    transaction_id: u64,
) -> Result<RootCommitRecord> {
    persist_raw_transaction_objects(store, state, transaction_id)
}

/// Re-sign received roots in the receiver key domain while preserving the
/// exact immutable extent identities used by a later incremental base.
#[cfg(feature = "replication-io")]
pub(crate) fn persist_received_transaction_objects(
    pool: &mut Pool,
    state: &FileSystemState,
    source: &CommittedRootSummary,
    extent_records: &[(ObjectKey, &[u8])],
) -> Result<RootCommitRecord> {
    let mut batch = PoolTransactionMetadataBatch::new(pool);
    let draft = persist_transaction_objects_impl(
        &mut batch,
        state,
        source.transaction_id,
        ManifestContent::Receipts {
            pool,
            chunk_evidence: None,
        },
        FilesystemObjectKeyspace::new(state.dataset_id()),
        None,
        Some(extent_records),
        None,
        None,
        false,
    )?;
    let entries = batch.into_entries();
    persist_staged_transaction_metadata(pool, &entries)?;
    Ok(draft.root)
}

#[cfg(test)]
fn persist_raw_transaction_objects(
    store: &mut LocalObjectStore,
    state: &FileSystemState,
    transaction_id: u64,
) -> Result<RootCommitRecord> {
    let content_entries = raw_content_manifest_entries_for_state(store, state)?;
    persist_transaction_objects_impl(
        store,
        state,
        transaction_id,
        ManifestContent::Prevalidated(&content_entries),
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
        None,
        None,
        None,
        None,
        false,
    )
    .map(|draft| draft.root)
}

#[cfg(test)]
fn raw_content_manifest_entries_for_state(
    store: &mut LocalObjectStore,
    state: &FileSystemState,
) -> Result<BTreeMap<InodeId, Vec<TransactionManifestEntry>>> {
    let mut entries = BTreeMap::new();
    for inode in state.inodes.values().filter(|inode| inode.is_file_like()) {
        let needs_inode_write = state.dirty_inodes.contains(&inode.inode_id)
            || !state.committed_inode_keys.contains_key(&inode.inode_id);
        let inode_entries = if needs_inode_write {
            ensure_versioned_content_object(store, inode, &state.content_compression_policy)?;
            transaction_manifest_entries_for_content(store, inode, false)?
        } else {
            transaction_manifest_entries_for_existing_content(store, inode)?
        };
        entries.insert(inode.inode_id, inode_entries);
    }
    Ok(entries)
}

// A Pool batch is private until it has checked every selected dependency.
// Direct raw writers instead check content before borrowing the writer.
enum ManifestContent<'a> {
    Receipts {
        pool: &'a Pool,
        chunk_evidence: Option<&'a mut PublicationChunkEvidence>,
    },
    #[cfg(test)]
    Prevalidated(&'a BTreeMap<InodeId, Vec<TransactionManifestEntry>>),
}

// Keep exactly the bytes used to compute this draft root's commitments.
// Publication can compare its private staged pages directly against them.
// Keep at most one bounded page in flight. Clean standalone maps and
// authenticated predecessor pages are not rewritten to fill a new page.
#[derive(Default)]
struct ExtentMapPack {
    rows: Vec<(InodeId, Vec<u8>)>,
    framed_bytes: usize,
}

impl ExtentMapPack {
    const ROOM: usize = crate::extent_map_group_wire::MAX_BYTES
        - crate::extent_map_group_wire::MAGIC.len() - 2;

    fn fits(bytes: &[u8]) -> bool {
        bytes.len() + 2 <= Self::ROOM && crate::extent_map_group_wire::owner(bytes).is_some()
    }

    fn push(
        &mut self,
        id: InodeId,
        bytes: Vec<u8>,
        store: &mut impl TransactionMetadataStore,
        keyspace: FilesystemObjectKeyspace,
        entries: &mut Vec<TransactionManifestEntry>,
        writes: &mut TransactionMetadataWrites,
    ) -> Result<()> {
        use crate::extent_map_group_wire as wire;
        let framed = bytes.len() + 2;
        if self.rows.first().is_some_and(|(first, _)| {
            wire::range(first.get()) != wire::range(id.get())
                || self.framed_bytes + framed > Self::ROOM
        }) {
            self.flush(store, keyspace, entries, writes)?;
        }
        self.rows.push((id, bytes));
        self.framed_bytes += framed;
        Ok(())
    }

    fn flush(
        &mut self,
        store: &mut impl TransactionMetadataStore,
        keyspace: FilesystemObjectKeyspace,
        entries: &mut Vec<TransactionManifestEntry>,
        writes: &mut TransactionMetadataWrites,
    ) -> Result<()> {
        use crate::transaction_extent_map::{encode_group, object_key, SelectedGroup};
        let (bytes, members) = match self.rows.as_slice() {
            [] => return Ok(()),
            [_] => (self.rows.pop().unwrap().1, None),
            many => {
                let bodies: Vec<_> = many.iter().map(|(_, body)| body.as_slice()).collect();
                let page = encode_group(&bodies)?;
                let members = many.iter().map(|(id, body)| (*id, object_key(keyspace, body))).collect();
                (page, Some(members))
            }
        };
        let edge = TransactionManifestEntry {
            role: TransactionManifestObjectRole::TransactionExtentMap,
            object_key: object_key(keyspace, &bytes),
            checksum: checksum64(&bytes),
        };
        if let Some(members) = members {
            store.put_extent_page(edge.object_key, &bytes)?;
            writes.extent_groups.push(SelectedGroup { edge: edge.clone(), members });
        } else {
            store.put_transaction_metadata(edge.object_key, &bytes)?;
        }
        entries.push(edge);
        self.rows.clear();
        self.framed_bytes = 0;
        Ok(())
    }
}

struct EncodedTransaction {
    root: RootCommitRecord,
    manifest: Vec<u8>,
    rows: TransactionManifestRecord,
}

fn persist_transaction_objects_impl<S: TransactionMetadataStore>(
    store: &mut S,
    state: &FileSystemState,
    transaction_id: u64,
    mut content: ManifestContent<'_>,
    keyspace: FilesystemObjectKeyspace,
    prior_manifest: Option<&IndexedTransactionManifest>,
    received_extents: Option<&[(ObjectKey, &[u8])]>,
    mut writes: Option<&mut TransactionMetadataWrites>,
    prior_pages: Option<&VerifiedPages>,
    pack_extent_maps: bool,
) -> Result<EncodedTransaction> {
    use TransactionManifestObjectRole::TransactionInode;

    // Direct snapshot/receive staging has no predecessor admission. Preserve
    // its full namespace write; the separate raw writer still checks exact
    // existing bytes when it carries a selected key.
    let reuse_namespace = prior_manifest.is_some();
    #[cfg(test)]
    let reuse_namespace = reuse_namespace || matches!(content, ManifestContent::Prevalidated(_));
    let mut manifest_entries = Vec::new();
    let mut current_bytes = Vec::new();
    let mut inodes = state.inodes.values().peekable();
    while let Some(inode) = inodes.next() {
        encode_inode_into(inode, &mut current_bytes)?;
        // Only the canonical mounted publication installs a new key for every
        // inode in a pack. Raw fixture writers still own standalone records.
        if let Some(prior) = prior_manifest.filter(|_| crate::transaction_inodes::can_pack(inode)) {
            let old = state.committed_inode_keys.get(&inode.inode_id).copied();
            // Avoid allocating a pack buffer for the steady-state singleton case.
            let pack_next = |next: &InodeRecord| {
                crate::transaction_inodes::can_pack(next)
                    && state.committed_inode_keys.get(&next.inode_id).copied() == old
            };
            if inodes.peek().is_some_and(|next| {
                inode.inode_id.get().checked_add(1) == Some(next.inode_id.get()) && pack_next(next)
            }) {
                let mut pack = crate::transaction_inodes::InodeObject::new(
                    inode.inode_id, current_bytes.as_slice(),
                );
                let mut dirty = state.dirty_inodes.contains(&inode.inode_id);
                while let Some(&next) = inodes.peek() {
                    if !pack.can_append(next.inode_id) || !pack_next(next) {
                        break;
                    }
                    encode_inode_into(next, &mut current_bytes)?;
                    if !pack.append(next.inode_id, &current_bytes) {
                        break;
                    }
                    dirty |= state.dirty_inodes.contains(&next.inode_id);
                    inodes.next();
                }
                if let Some(entry) = old.filter(|_| !dirty).map(|key| {
                    prior.matching_metadata_entry(key, TransactionInode, pack.finish(),
                        "clean inode page reference is missing from committed manifest")
                }).transpose()?.flatten() {
                    manifest_entries.push(entry);
                } else {
                    let key = keyspace.transaction_inode(transaction_id, inode.inode_id);
                    let bytes = pack.finish();
                    store.put_transaction_metadata(key, bytes)?;
                    manifest_entries.push(TransactionManifestEntry {
                        role: TransactionInode, object_key: key, checksum: checksum64(bytes),
                    });
                    if let Some(writes) = writes.as_deref_mut() {
                        writes.inodes.extend(pack.ids.into_iter().map(|id| (id, key)));
                    }
                }
                continue;
            }
        }
        let clean_key = if !reuse_namespace || state.dirty_inodes.contains(&inode.inode_id) {
            None
        } else {
            state.committed_inode_keys.get(&inode.inode_id).copied()
        };
        let inherited_inode = match (prior_manifest, clean_key) {
            (Some(prior), Some(key)) => prior.matching_metadata_entry(
                key,
                TransactionInode,
                &current_bytes,
                "clean inode reference is missing from committed manifest",
            )?,
            (None, Some(key)) => {
                let bytes =
                    store
                        .get_transaction_metadata(key)?
                        .ok_or(FileSystemError::CorruptState {
                            reason: "clean inode reference points to missing object",
                        })?;
                (current_bytes == bytes).then(|| TransactionManifestEntry {
                    role: TransactionInode,
                    object_key: key,
                    checksum: checksum64(&bytes),
                })
            }
            (_, None) => None,
        };
        if inode.is_file_like() {
            match &mut content {
                ManifestContent::Receipts {
                    pool,
                    chunk_evidence,
                } if inode.size != 0 => {
                    // The same exact old inode bytes authorize reuse of its
                    // content span, unless its content needs receipt checks.
                    match (prior_manifest, inherited_inode.as_ref()) {
                        (Some(prior), Some(entry))
                            if !state.dirty_content.contains(&inode.inode_id) =>
                        {
                            manifest_entries.extend_from_slice(prior.content_entries(
                                inode,
                                entry.object_key,
                                keyspace,
                            )?);
                        }
                        _ => manifest_entries.extend(checked_pool_content_manifest_entries(
                            pool,
                            inode,
                            keyspace,
                            prior_manifest,
                            chunk_evidence.as_deref_mut(),
                            None,
                        )?),
                    }
                }
                ManifestContent::Receipts { .. } => {}
                #[cfg(test)]
                ManifestContent::Prevalidated(entries) => {
                    manifest_entries.extend_from_slice(entries.get(&inode.inode_id).ok_or(
                        FileSystemError::CorruptState {
                            reason: "mounted transaction is missing prevalidated content entries",
                        },
                    )?)
                }
            }
        }

        manifest_entries.push(match inherited_inode {
            Some(entry) => entry,
            None => {
                let inode_key = keyspace.transaction_inode(transaction_id, inode.inode_id);
                store.put_transaction_metadata(inode_key, &current_bytes)?;
                if let Some(writes) = writes.as_deref_mut() {
                    writes.inodes.insert(inode.inode_id, inode_key);
                }
                TransactionManifestEntry {
                    role: TransactionInode,
                    object_key: inode_key,
                    checksum: checksum64(&current_bytes),
                }
            }
        });

        if inode.carries_child_namespace() {
            let directory = state.directories.get(&inode.inode_id).ok_or(
                FileSystemError::CorruptState { reason: "directory inode has no directory table" },
            )?;
            let (bytes, pages) = directory.stage_record(
                inode, transaction_id, keyspace, received_extents.is_some(),
                |entry| prior_manifest.is_some_and(|prior| prior.entry(entry.object_key) == Some(entry)),
                |key, bytes| {
                    if received_extents.is_some() {
                        if let Some(existing) = store.get_transaction_metadata(key)? {
                            if existing == bytes { return Ok(()); }
                            return Err(FileSystemError::CorruptState {
                                reason: "received immutable directory page conflicts with target bytes",
                            });
                        }
                    }
                    store.put_transaction_metadata(key, bytes)
                },
            )?;
            let role = TransactionManifestObjectRole::TransactionDirectory;
            let mut retained_root = None;
            if reuse_namespace && !state.dirty_dirs.contains(&inode.inode_id) {
                if let Some(&key) = state.committed_directory_keys.get(&inode.inode_id) {
                    retained_root = if let Some(prior) = prior_manifest {
                        prior.matching_metadata_entry(key, role, &bytes,
                            "clean directory reference is missing from committed manifest")?
                    } else {
                        let existing = store.get_transaction_metadata(key)?.ok_or(
                            FileSystemError::CorruptState { reason: "clean directory reference points to missing object" },
                        )?;
                        (existing == bytes).then(|| TransactionManifestEntry {
                            role, object_key: key, checksum: checksum64(&bytes),
                        })
                    };
                }
            }
            let root = match retained_root {
                Some(root) => root,
                None => {
                    let key = keyspace.transaction_directory(transaction_id, inode.inode_id);
                    store.put_transaction_metadata(key, &bytes)?;
                    if let Some(writes) = writes.as_deref_mut() {
                        writes.directories.insert(inode.inode_id);
                    }
                    TransactionManifestEntry { role, object_key: key, checksum: checksum64(&bytes) }
                }
            };
            manifest_entries.push(root);
            manifest_entries.extend(pages);
        }
    }
    let inode_count = state.inodes.len() as u64;
    let bitmap_words = state.next_inode_id_raw().div_ceil(64) as usize;
    let mut inode_allocation_bitmap = vec![0u64; bitmap_words];
    for inode_id in state.inodes.keys() {
        let idx = (inode_id.get() - 1) as usize;
        inode_allocation_bitmap[idx / 64] |= 1u64 << (idx % 64);
    }
    // Cold publication binds each map to this transaction; a mounted
    // successor may retain the exact map from its authenticated predecessor.
    if let Some(extents) = received_extents {
        // Receive already validated the complete source closure. Keep its
        // physical extent edges in order, and make the target authenticate
        // the same bodies before selecting the destination root.
        for &(source_key, bytes) in extents {
            let key = crate::transaction_extent_map::object_key(keyspace, bytes);
            if key != source_key {
                return Err(FileSystemError::CorruptState {
                    reason: "received extent edge does not match the target dataset keyspace",
                });
            }
            match store.get_transaction_metadata(key)? {
                Some(current) if current == bytes => (),
                Some(_) => return Err(FileSystemError::CorruptState {
                    reason: "received immutable extent object conflicts with target bytes",
                }),
                None => store.put_transaction_metadata(key, bytes)?,
            }
            manifest_entries.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::TransactionExtentMap,
                object_key: key,
                checksum: checksum64(bytes),
            });
        }
    } else {
        let extent_maps = state.extent_maps.lock().unwrap();
        let mut matching_group_members = BTreeMap::new();
        if let Some(prior) = prior_manifest {
            for group in state.selected_extent_groups.iter() {
                // A stale hint must not reopen an object outside this predecessor.
                if prior.entry(group.edge.object_key) != Some(&group.edge) {
                    continue;
                }
                let mut matches = 0;
                for &(id, key) in &group.members {
                    let Some((map, &birth)) = extent_maps.get(&id)
                        .zip(state.last_extent_map_write_tx.get(&id))
                        .filter(|_| state.inodes.get(&id).is_some_and(InodeRecord::is_file_like))
                    else {
                        continue;
                    };
                    let encoded = crate::transaction_extent_map::encode_storage(id, birth, map)?;
                    if encoded.pages.is_empty()
                        && crate::transaction_extent_map::object_key(keyspace, &encoded.root) == key
                    {
                        matching_group_members.insert(id, false);
                        matches += 1;
                    }
                }
                if matches == group.members.len() {
                    manifest_entries.push(group.edge.clone());
                    if let Some(writes) = writes.as_deref_mut() {
                        writes.extent_groups.push(group.clone());
                    }
                    for &(id, _) in &group.members {
                        matching_group_members.insert(id, true);
                    }
                }
            }
        }
        let mut pack = ExtentMapPack::default();
        for (&inode_id, extent_map) in extent_maps.iter() {
            let group_member = matching_group_members.get(&inode_id).copied();
            if group_member == Some(true) {
                continue;
            }
            let Some(inode) = state.inodes.get(&inode_id) else {
                continue;
            };
            if !inode.is_file_like() {
                continue;
            }
            let role = TransactionManifestObjectRole::TransactionExtentMap;
            let prior_birth = state.last_extent_map_write_tx.get(&inode_id).copied();
            let birth = prior_birth
                .filter(|birth| {
                    prior_manifest.is_some_and(|p| *birth != 0 && *birth <= p.manifest().transaction_id)
                })
                .unwrap_or(transaction_id);
            let mut encoded = crate::transaction_extent_map::encode_storage(inode_id, birth, extent_map)?;
            let old_root = crate::transaction_extent_map::object_key(keyspace, &encoded.root);
            let retained = prior_manifest.is_some_and(|p| p.entry(old_root).is_some());
            // Splitting the page changes placement, not the identity of an
            // exact unchanged member. Include its standalone body in the
            // batch so the Pool verifies any existing receipt before reuse.
            if !retained && group_member != Some(false) {
                crate::transaction_extent_map::set_birth(&mut encoded.root, transaction_id);
                if let Some(writes) = writes.as_deref_mut() { writes.extent_maps.push(inode_id); }
            }
            if pack_extent_maps
                && !retained
                && group_member != Some(false)
                && encoded.pages.is_empty()
                && ExtentMapPack::fits(&encoded.root)
            {
                let notes = writes.as_deref_mut().expect("mounted pack has write notes");
                pack.push(inode_id, encoded.root, store, keyspace, &mut manifest_entries, notes)?;
                continue;
            }
            for (is_page, bytes) in encoded.pages.iter().map(|p| (true, p)).chain([(false, &encoded.root)]) {
                let key = crate::transaction_extent_map::object_key(keyspace, bytes);
                let row = TransactionManifestEntry { role, object_key: key, checksum: checksum64(bytes) };
                if let Some(entry) = prior_manifest.and_then(|prior| prior.entry(key)) {
                    if *entry != row {
                        return Err(FileSystemError::CorruptState {reason: "immutable extent object does not match authenticated predecessor"});
                    }
                } else if is_page || group_member == Some(false) {
                    store.put_extent_page(key, bytes)?;
                } else {
                    store.put_transaction_metadata(key, bytes)?;
                }
                manifest_entries.push(row);
            }
        }
        if let Some(notes) = writes.as_deref_mut() {
            pack.flush(store, keyspace, &mut manifest_entries, notes)?;
        }
        drop(extent_maps);
    }

    let superblock = SuperblockRecord {
        next_inode_id: state.next_inode_id_raw(),
        generation: state.generation,
        inode_count,
        inode_allocation_bitmap,
        space_counters: *state.space_accounting.counters(),
        format_version_min: CURRENT_FORMAT_VERSION,
        format_version_max: CURRENT_FORMAT_VERSION,
    };
    let superblock_bytes = encode_superblock(&superblock);
    let superblock_checksum = checksum64(&superblock_bytes);
    let superblock_key = keyspace.transaction_superblock(transaction_id);
    store.put_transaction_metadata(superblock_key, &superblock_bytes)?;
    manifest_entries.push(TransactionManifestEntry {
        role: TransactionManifestObjectRole::TransactionSuperblock,
        object_key: superblock_key,
        checksum: superblock_checksum,
    });

    // Write snapshot catalog entries as separate transaction objects.
    for snapshot in state.snapshots.values() {
        let snap_key = keyspace.transaction_snapshot(transaction_id, &snapshot.name);
        let snap_bytes = encode_snapshot_record(snapshot);
        store.put_transaction_metadata(snap_key, &snap_bytes)?;
        manifest_entries.push(TransactionManifestEntry {
            role: TransactionManifestObjectRole::TransactionSnapshotCatalogEntry,
            object_key: snap_key,
            checksum: checksum64(&snap_bytes),
        });
    }

    let manifest = TransactionManifestRecord {
        transaction_id,
        generation: state.generation,
        entries: manifest_entries,
    };
    let manifest_entry_count = manifest.entries.len() as u64;
    let manifest_bytes = encode_transaction_manifest(&manifest);
    let manifest_checksum = checksum64(&manifest_bytes);
    manifest_pages::write(
        keyspace,
        transaction_id,
        &manifest_bytes,
        prior_pages,
        |key, page| store.put_transaction_metadata(key, page),
    )?;

    let authentication =
        root_authentication_record_for_bytes(&superblock_bytes, Some(&manifest_bytes));
    let root = RootCommitRecord {
        slot: root_slot_for_transaction(transaction_id),
        transaction_id,
        generation: state.generation,
        next_inode_id: state.next_inode_id_raw(),
        inode_count: superblock.inode_count,
        superblock_checksum,
        manifest_checksum,
        manifest_entry_count,
        root_authentication: Some(authentication),
    };
    Ok(EncodedTransaction {
        root,
        manifest: manifest_bytes,
        rows: manifest,
    })
}

#[cfg(test)]
pub(crate) fn publish_root_commit(
    store: &mut LocalObjectStore,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<()> {
    let signed = sign_root_commit(root, root_authentication_key)?;
    store.put(
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID).root_slot(signed.slot),
        &encode_root_commit(&signed),
    )?;
    Ok(())
}

pub(crate) fn root_slot_for_transaction(transaction_id: u64) -> u64 {
    transaction_id % FILESYSTEM_ROOT_SLOT_COUNT
}

/// Choose the transaction id for the next mounted commit so root-slot
/// retention advances by one committed root, independent of how many
/// mutations the commit contains.
///
/// Transaction id is publication order; filesystem generation is logical
/// mutation order. A mutation burst may advance `state.generation` by several
/// complete turns of the root ring, so round the transaction floor forward to
/// the successor slot without rewriting the state's generation.
pub(crate) fn next_mounted_commit_transaction_id(
    state_generation: u64,
    previous_root: &CommittedRootSummary,
) -> Result<u64> {
    if previous_root.slot >= FILESYSTEM_ROOT_SLOT_COUNT
        || previous_root.slot != root_slot_for_transaction(previous_root.transaction_id)
    {
        return Err(FileSystemError::CorruptState {
            reason: "selected committed root does not match the root-slot ring",
        });
    }

    let previous_successor =
        previous_root
            .transaction_id
            .checked_add(1)
            .ok_or(FileSystemError::CorruptState {
                reason: "committed-root transaction id space is exhausted",
            })?;
    let lower_bound = state_generation
        .max(previous_successor)
        .max(ROOT_COMMIT_MIN_TRANSACTION_ID);
    let successor_slot = (previous_root.slot + 1) % FILESYSTEM_ROOT_SLOT_COUNT;
    let lower_slot = root_slot_for_transaction(lower_bound);
    let slot_adjustment = if lower_slot <= successor_slot {
        successor_slot - lower_slot
    } else {
        FILESYSTEM_ROOT_SLOT_COUNT - (lower_slot - successor_slot)
    };

    lower_bound
        .checked_add(slot_adjustment)
        .ok_or(FileSystemError::CorruptState {
            reason: "committed-root transaction id space is exhausted",
        })
}

#[cfg(all(test, target_os = "linux"))]
mod mounted_reclaim_test;

#[cfg(test)]
mod prior_manifest_tests {
    use super::*;

    #[test]
    fn combined_checkpoint_consumes_a_checked_wave_only_for_its_predecessor() {
        use crate::reclaim_persistence::{
            self, tests::{prepare_bounded_pages, CheckedQueue, FinishedReclaimReadWave},
        };
        use crate::{LocalFileSystem, ReclaimObjectKey, ReclaimQueueEntry, ReclaimQueueFamily, RecoveryPolicy};
        use std::{fs::OpenOptions, os::unix::fs::FileExt, sync::Arc};
        use tidefs_local_object_store::StoreOptions;
        use tidefs_pool_runtime::{FilesystemReclaimQueueUpdate, ReplacementReadCredit, ROOT_DATASET_ID};

        struct Completion(Arc<()>, FinishedReclaimReadWave);

        struct Parked {
            id: Arc<()>,
            dirty: Arc<()>,
            queue: Vec<(ReclaimObjectKey, ReclaimQueueEntry)>,
            checkpoint: CombinedFilesystemCheckpoint,
        }

        // The real adapter still has to supply its version under the
        // mutation gate. This fixture uses a token, not dirty-range equality.
        fn collect(
            slot: &mut Option<Parked>,
            Completion(id, wave): Completion,
            cancelled: bool,
            dirty: &Arc<()>,
            runtime: &mut PoolRuntime,
            queue: &mut BPlusTreeReclaimQueue,
        ) -> Result<Option<FilesystemStatePublication>> {
            if !slot.as_ref().is_some_and(|pending| Arc::ptr_eq(&pending.id, &id)) {
                return Ok(None);
            }
            let pending = slot.take().unwrap();
            if cancelled || !Arc::ptr_eq(dirty, &pending.dirty) || queue.entries() != pending.queue {
                return Ok(None);
            }
            match wave.collect(runtime, pending.checkpoint.replacement_queue())? {
                CheckedQueue::Stale => Ok(None),
                CheckedQueue::Current(reclaim) => pending.checkpoint.select(runtime, queue, reclaim).map(Some),
            }
        }

        fn damaged_page<T>(disk: &std::fs::File, offset: u64, read: impl FnOnce() -> T) -> T {
            let mut original = [0];
            disk.read_exact_at(&mut original, offset).unwrap();
            disk.write_all_at(&[original[0] ^ 1], offset).unwrap();
            disk.sync_data().unwrap();
            let result = read();
            disk.write_all_at(&original, offset).unwrap();
            disk.sync_data().unwrap();
            result
        }

        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let devices = [member];
        let auth = RootAuthenticationKey::demo_key();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), &devices, "tidefs", Default::default(), StoreOptions::default(), auth, policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open(RecoveryPolicy::default());
        fs.create_file("/guard", 0o640).unwrap();
        let data = [0x55; 4096];
        fs.write_file("/guard", 0, &data).unwrap();
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let queue = Mutex::new(BPlusTreeReclaimQueue::new());
        let entry = |prefix| {
            ReclaimQueueEntry::new(ReclaimObjectKey([prefix; 32]), -1, ReclaimQueueFamily::Extent)
        };
        queue.lock().unwrap().insert(entry(1));
        let Some(reclaim_persistence::PendingQueue::Paged { index, pages }) =
            reclaim_persistence::pending_checkpoint(&fs.store, keyspace, &queue.lock().unwrap()).unwrap()
        else { panic!("expected a predecessor index") };
        fs.store.publish_filesystem_reclaim_queue(FilesystemReclaimQueueUpdate {
            dataset_id: ROOT_DATASET_ID, index: &index, pages: &pages,
        }).unwrap();

        let stage = |runtime: &PoolRuntime| {
            let (prior, _) = load_authenticated_runtime_manifest(runtime, ROOT_DATASET_ID, auth).unwrap();
            let (state, root) = crate::recovery::load_canonical_committed_state_for_dataset(
                runtime, ROOT_DATASET_ID, auth,
            ).unwrap();
            let tx = next_mounted_commit_transaction_id(state.generation, &root.summary()).unwrap();
            let (sealed, entries) = stage_state_with_pool_at_transaction(
                runtime.pool(), &state, TransactionIdentity::VacantRingSuccessor(tx),
                auth, Some(&prior), None, true,
                false,
            ).unwrap();
            let mut candidate = queue.lock().unwrap().clone();
            candidate.insert(entry(2));
            CombinedFilesystemCheckpoint {
                keyspace,
                root_bytes: encode_root_commit(&sealed.signed),
                publication: FilesystemStatePublication {
                    root: sealed.signed,
                    inode_writes: sealed.writes.inodes,
                    directory_write_ids: sealed.writes.directories,
                    extent_map_write_ids: sealed.writes.extent_maps,
                    extent_groups: sealed.writes.extent_groups,
                    sealed_metadata: sealed.sealed_metadata,
                },
                unwritten_bytes: state.space_accounting.counters().reserved_bytes,
                entries,
                candidate: CheckpointQueue::Replacement(candidate),
                protected_rollback: false,
            }
        };
        let dirty = Arc::new(());
        let park = |runtime: &PoolRuntime| {
            let mut credit = ReplacementReadCredit { reads: 16, bytes: 32 << 10 };
            let wave = prepare_bounded_pages(runtime, keyspace, &mut credit, 2, 4096).unwrap().unwrap();
            let source = runtime.pool().replacement_read_source().unwrap().unwrap();
            let id = Arc::new(());
            let queue_snapshot = queue.lock().unwrap().entries();
            let parked = Parked {
                id: Arc::clone(&id),
                dirty: Arc::clone(&dirty),
                queue: queue_snapshot,
                checkpoint: stage(runtime),
            };
            // Both the sealed candidate and the check are owned; the live
            // queue need not hold a guard while the member read is in flight.
            (Some(parked), move || std::thread::spawn(move || Completion(id, wave.finish(&source, || false))))
        };

        let selection = fs.store.pool().raw_canonical_selection();
        let writes = fs.store.pool().stats().total_write_ops;
        let live = queue.lock().unwrap().entries();
        let (mut slot, run) = park(&fs.store);
        let (mut other, run_other) = park(&fs.store);
        let completion = run().join().unwrap();
        assert!(collect(&mut other, completion, false, &dirty, &mut fs.store, &mut queue.lock().unwrap()).unwrap().is_none());
        assert!(other.is_some(), "foreign result must not consume the pending attempt");
        let ready = run_other().join().unwrap();
        assert!(collect(&mut other, ready, true, &dirty, &mut fs.store, &mut queue.lock().unwrap()).unwrap().is_none());
        assert!(other.is_none());
        drop(slot.take());

        let (mut slot, run) = park(&fs.store);
        let ready = run().join().unwrap();
        assert!(collect(&mut slot, ready, false, &Arc::new(()), &mut fs.store, &mut queue.lock().unwrap()).unwrap().is_none());

        let (mut slot, run) = park(&fs.store);
        let ready = run().join().unwrap();
        {
            let mut live_queue = queue.lock().unwrap();
            let original = live_queue.clone();
            live_queue.insert(entry(3));
            let changed = live_queue.entries();
            assert!(collect(&mut slot, ready, false, &dirty, &mut fs.store, &mut live_queue).unwrap().is_none());
            assert_eq!(live_queue.entries(), changed);
            *live_queue = original;
        }

        let offset = fs.store.pool().raw_primary_store().location_of(pages[0].0).unwrap().payload_offset;
        let disk = OpenOptions::new().read(true).write(true).open(&devices[0]).unwrap();
        let (mut slot, run) = park(&fs.store);
        let failed = damaged_page(&disk, offset, || run().join().unwrap());
        let error = collect(&mut slot, failed, false, &dirty, &mut fs.store, &mut queue.lock().unwrap()).unwrap_err();
        assert!(error.to_string().contains("checksum"), "unexpected fault: {error}");
        assert_eq!(fs.store.pool().raw_canonical_selection(), selection);
        assert_eq!(fs.store.pool().stats().total_write_ops, writes);
        assert_eq!(queue.lock().unwrap().entries(), live);

        let (mut slot, run) = park(&fs.store);
        let failed = damaged_page(&disk, offset, || run().join().unwrap());
        assert!(queue.try_lock().is_ok());
        fs.store.publish_filesystem_reclaim_queue(FilesystemReclaimQueueUpdate {
            dataset_id: ROOT_DATASET_ID, index: &index, pages: &[],
        }).unwrap();
        let selected = fs.store.pool().raw_canonical_selection().unwrap();
        let writes = fs.store.pool().stats().total_write_ops;
        let live = queue.lock().unwrap().entries();
        assert!(collect(&mut slot, failed, false, &dirty, &mut fs.store, &mut queue.lock().unwrap()).unwrap().is_none());
        assert_eq!(queue.lock().unwrap().entries(), live);
        assert_eq!(fs.store.pool().raw_canonical_selection(), Some(selected));
        assert_eq!(fs.store.pool().stats().total_write_ops, writes);

        let (mut slot, run) = park(&fs.store);
        let checked = run().join().unwrap();
        assert_eq!(queue.lock().unwrap().entries(), live);
        let publication = collect(&mut slot, checked, false, &dirty, &mut fs.store, &mut queue.lock().unwrap()).unwrap().unwrap();
        assert_ne!(fs.store.pool().raw_canonical_selection(), Some(selected));
        assert_eq!(queue.lock().unwrap().entries(), reclaim_persistence::load(&fs.store, keyspace).unwrap().entries());
        let want = queue.lock().unwrap().entries();
        fs.store.pool_mut().sync_all().unwrap();
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);

        for policy in [RecoveryPolicy::ReadOnly, RecoveryPolicy::default()] {
            let mut cold = open(policy);
            assert_eq!(cold.selected_committed_root_summary().unwrap(), publication.root.summary());
            assert_eq!(cold.read_file("/guard").unwrap(), data);
            assert_eq!(reclaim_persistence::load(&cold.store, keyspace).unwrap().entries(), want);
            cold.recovery_policy = RecoveryPolicy::ReadOnly;
        }
    }

    fn manifest_entry(
        role: TransactionManifestObjectRole,
        object_key: ObjectKey,
        payload: &[u8],
    ) -> TransactionManifestEntry {
        TransactionManifestEntry {
            role,
            object_key,
            checksum: checksum64(payload),
        }
    }

    #[test]
    fn snapshot_rollback_payload_queue_refuses_a_partial_difference() {
        use TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
        let rows = [
            manifest_entry(
                VersionedContent,
                ObjectKey::from_bytes([1; 32]),
                b"retained",
            ),
            manifest_entry(VersionedContent, ObjectKey::from_bytes([2; 32]), b"omitted"),
            manifest_entry(
                VersionedContentChunk,
                ObjectKey::from_bytes([3; 32]),
                b"omitted chunk",
            ),
        ];
        let old = TransactionManifestRecord {
            transaction_id: 1,
            generation: 1,
            entries: rows.to_vec(),
        };
        let old = decode_indexed_transaction_manifest(&encode_transaction_manifest(&old)).unwrap();
        let next = SuccessorKeys {
            changed: HashMap::from([(rows[0].object_key, 0)]),
            kept: BTreeMap::new(),
        };
        let queue = BPlusTreeReclaimQueue::new();
        assert!(rollback_payload_queue(&queue, &old, &next, 1, 64 * 1024).is_none());
        let candidate = rollback_payload_queue(&queue, &old, &next, 2, 64 * 1024).unwrap();
        assert_eq!(candidate.len(), 2);
        assert!(rollback_payload_queue(&queue, &old, &next, 2, candidate.encoded_len() - 1).is_none());
        assert!(queue.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn selected_late_manifest_page_refuses_dirty_directory_fsync_and_readonly_import() {
        use crate::{LocalFileSystem, RecoveryPolicy};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        use tidefs_pool_runtime::ROOT_DATASET_ID;

        for missing in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let devices = [dir.path().join("member.img")];
            std::fs::File::create(&devices[0])
                .unwrap()
                .set_len(512 << 20)
                .unwrap();
            let auth = RootAuthenticationKey::demo_key();
            let open = |policy| {
                LocalFileSystem::open_with_block_devices_and_recovery_policy(
                    dir.path(),
                    &devices,
                    "tidefs",
                    PoolRedundancyPolicy::default(),
                    StoreOptions::default(),
                    auth,
                    policy,
                )
            };
            let mut fs = open(RecoveryPolicy::default()).unwrap();
            fs.stop_background_scheduler();
            fs.set_max_uncommitted_mutations(8192).unwrap();
            fs.set_auto_commit(false).unwrap();
            // Directories cannot use packed inode records. The actual live
            // writer emits at least two rows per directory, so no counterfeit
            // root or synthetic manifest is needed to exercise a late page.
            fs.create_dir("/fixture", 0o755).unwrap();
            for i in 0..6100 {
                fs.create_dir(format!("/fixture/d{i:04}"), 0o755).unwrap();
            }
            fs.create_file("/ack", 0o600).unwrap();
            fs.write_file("/ack", 0, b"already acknowledged").unwrap();
            fs.fsync_file("/ack").unwrap();
            fs.fsync_directory("/").unwrap();
            fs.close_mounted().unwrap();
            drop(fs);

            let clean = open(RecoveryPolicy::ReadOnly).unwrap();
            assert_eq!(clean.read_file("/ack").unwrap(), b"already acknowledged");
            assert!(clean.stat("/fixture/d6099").is_ok());
            drop(clean);
            let mut fs = open(RecoveryPolicy::default()).unwrap();
            fs.stop_background_scheduler();
            fs.set_auto_commit(false).unwrap();
            let keyspace = FilesystemObjectKeyspace::new(ROOT_DATASET_ID);
            let selected = fs
                .pool_runtime()
                .dataset_root(ROOT_DATASET_ID)
                .unwrap()
                .clone();
            let root =
                decode_root_commit(&fs.pool_runtime().load_root_reference(selected).unwrap())
                    .unwrap();
            let pool = fs.pool_runtime().pool();
            let marker = get_pool_transaction_metadata(
                pool,
                keyspace.transaction_manifest(root.transaction_id),
            )
            .unwrap()
            .unwrap();
            let (_, pages) = manifest_page_keys(
                keyspace,
                root.transaction_id,
                &marker,
                Some(root.manifest_entry_count),
            )
            .unwrap()
            .expect("actual directory tree must require manifest pages");
            let pages: Vec<_> = pages.collect();
            assert!(pages.len() >= 3);
            let late = *pages.last().unwrap();
            let mut changed = get_pool_transaction_metadata(pool, late).unwrap().unwrap();
            fs.create_dir("/pending", 0o755).unwrap();
            assert!(fs.directory_has_pending_sync_work(crate::ROOT_INODE_ID));
            let ack = fs.latest_local_ack_receipt();
            let pool = fs
                .pool_runtime_mut("inject selected page fault in temporary QA member")
                .unwrap()
                .pool_mut();
            if missing {
                assert!(pool.delete(DeviceIoClass::Metadata, late).unwrap());
                assert!(get_pool_transaction_metadata(pool, late).unwrap().is_none());
            } else {
                changed[9] ^= 0x40;
                pool.put(DeviceIoClass::Metadata, late, &changed).unwrap();
                // The Pool reads this replacement successfully under a valid
                // receipt; only filesystem root authentication should refuse it.
                assert_eq!(
                    get_pool_transaction_metadata(pool, late).unwrap(),
                    Some(changed)
                );
            }
            pool.sync_all().unwrap();
            let cause = if missing {
                "filesystem transaction manifest page is missing"
            } else {
                "canonical filesystem transaction manifest failed root authentication"
            };
            assert!(
                matches!(fs.fsync_directory("/"), Err(FileSystemError::CorruptState { reason }) if reason == cause)
            );
            assert_eq!(fs.latest_local_ack_receipt(), ack);
            assert_eq!(
                fs.pool_runtime().dataset_root(ROOT_DATASET_ID),
                Some(&selected)
            );
            // This test must not let Drop try the unacknowledged operation.
            fs.arm_mutation_reopen_fence();
            drop(fs);

            let error =
                open(RecoveryPolicy::ReadOnly).expect_err("damaged selected root cannot open");
            let cause = if missing {
                cause
            } else {
                "transaction manifest checksum does not match root commit"
            };
            assert!(
                matches!(error, FileSystemError::CorruptState { reason } if reason == cause),
                "{error:?}"
            );
        }
    }

    #[test]
    fn staged_successor_requires_exact_batch_objects_without_falling_back_to_disk() {
        use tidefs_local_object_store::{
            DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, PoolConfig, PoolProperties,
            StoreOptions,
        };
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let mut pool = Pool::create(
            PoolConfig {
                name: "staged-successor".into(),
                root_path: dir.path().to_path_buf(),
                devices: vec![DeviceConfig {
                    path: data.clone(),
                    backing: DeviceBacking::DirectoryObjectStoreCompat,
                    media_class: Default::default(),
                    class: DeviceClass::Data,
                    kind: DeviceKind::Single { path: data },
                    encryption: None,
                    compression: None,
                }],
            },
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .unwrap();
        let state = crate::recovery::initial_state();
        let keyspace = FilesystemObjectKeyspace::new(state.dataset_id());
        let auth = RootAuthenticationKey::demo_key();
        let transaction_id = 8;
        let mut batch = PoolTransactionMetadataBatch::new(&pool);
        let draft = persist_transaction_objects_impl(
            &mut batch,
            &state,
            transaction_id,
            ManifestContent::Receipts {
                pool: &pool,
                chunk_evidence: None,
            },
            keyspace,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let signed = sign_root_commit(&draft.root, auth).unwrap();
        let prior = TransactionManifestRecord {
            transaction_id: 7,
            generation: 1,
            entries: Vec::new(),
        };
        let prior = AuthenticatedPredecessor {
            root_code: RootAuthenticationCode::ZERO,
            manifest: decode_indexed_transaction_manifest(&encode_transaction_manifest(&prior)).unwrap(),
            pages: VerifiedPages::default(),
        };
        validate_staged_runtime_successor(&batch, state.dataset_id(), &draft, &signed, auth, &prior)
            .unwrap();
        let key = draft.rows.entries
            .iter()
            .find(|e| e.role == TransactionManifestObjectRole::TransactionInode)
            .unwrap()
            .object_key;
        let exact = batch.pending.remove(&key).unwrap();
        let pending = batch.pending;
        pool.put_prepublication_metadata_batch(&[(key, exact.clone())])
            .unwrap();
        let mut batch = PoolTransactionMetadataBatch { pending, ..PoolTransactionMetadataBatch::new(&pool) };
        assert_eq!(
            get_pool_transaction_metadata(batch.pool, key)
                .unwrap()
                .as_deref(),
            Some(exact.as_slice())
        );
        assert!(matches!(
            validate_staged_runtime_successor(&batch, state.dataset_id(), &draft, &signed, auth, &prior),
            Err(FileSystemError::CorruptState {
                reason: "staged manifest metadata entry is missing"
            })
        ));
        // The key exists in the authenticated predecessor, but a different
        // role or checksum cannot authorize reuse of those bytes.
        for (role, payload) in [
            (TransactionManifestObjectRole::TransactionDirectory, exact.as_slice()),
            (TransactionManifestObjectRole::TransactionInode, b"older bytes".as_slice()),
        ] {
            let prior_with_different_entry = TransactionManifestRecord {
                transaction_id: 7,
                generation: 1,
                entries: vec![manifest_entry(role, key, payload)],
            };
            let index = AuthenticatedPredecessor {
                root_code: RootAuthenticationCode::ZERO,
                manifest: decode_indexed_transaction_manifest(&encode_transaction_manifest(&prior_with_different_entry)).unwrap(),
                pages: VerifiedPages::default(),
            };
            assert!(matches!(
                validate_staged_runtime_successor(&batch, state.dataset_id(), &draft, &signed, auth, &index),
                Err(FileSystemError::CorruptState {
                    reason: "staged manifest metadata entry is missing"
                })
            ));
        }
        batch.pending.insert(key, b"different bytes".to_vec());
        assert!(matches!(
            validate_staged_runtime_successor(&batch, state.dataset_id(), &draft, &signed, auth, &prior),
            Err(FileSystemError::CorruptState {
                reason: "prepared manifest metadata entry checksum mismatch"
            })
        ));
        batch.pending.insert(key, exact);
        validate_staged_runtime_successor(&batch, state.dataset_id(), &draft, &signed, auth, &prior)
            .unwrap();
        let entries = batch.into_entries();
        pool.put_prepublication_metadata_batch(&entries).unwrap();
    }

    #[test]
    fn staged_manifest_rejects_bad_page_even_with_exact_signed_draft() {
        use tidefs_local_object_store::{
            DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, PoolConfig, PoolProperties,
            StoreOptions,
        };
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let pool = Pool::create(
            PoolConfig {
                name: "exact-staged-pages".into(),
                root_path: dir.path().join("pool"),
                devices: vec![DeviceConfig {
                    path: data.clone(),
                    backing: DeviceBacking::DirectoryObjectStoreCompat,
                    media_class: Default::default(),
                    class: DeviceClass::Data,
                    kind: DeviceKind::Single { path: data },
                    encryption: None,
                    compression: None,
                }],
            },
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        ).unwrap();
        let dataset = tidefs_pool_runtime::ROOT_DATASET_ID;
        let keyspace = FilesystemObjectKeyspace::new(dataset);
        let auth = RootAuthenticationKey::demo_key();
        let tx = 8;
        let count = 20_000;
        let superblock = encode_superblock(&SuperblockRecord {
            generation: tx,
            next_inode_id: 2,
            inode_count: 1,
            inode_allocation_bitmap: vec![1],
            space_counters: Default::default(),
            format_version_min: CURRENT_FORMAT_VERSION,
            format_version_max: CURRENT_FORMAT_VERSION,
        });
        let superblock_key = keyspace.transaction_superblock(tx);
        let record = TransactionManifestRecord {
            transaction_id: tx,
            generation: tx,
            entries: (0_u64..count).map(|id| {
                manifest_entry(TransactionManifestObjectRole::VersionedContentChunk,
                    ObjectKey::from_name(id.to_le_bytes()), b"checked content")
            }).chain(std::iter::once(manifest_entry(
                TransactionManifestObjectRole::TransactionSuperblock, superblock_key, &superblock,
            ))).collect(),
        };
        let manifest = encode_transaction_manifest(&record);
        let root = RootCommitRecord {
            slot: root_slot_for_transaction(tx),
            transaction_id: tx,
            generation: tx,
            next_inode_id: 2,
            inode_count: 1,
            superblock_checksum: checksum64(&superblock),
            manifest_checksum: checksum64(&manifest),
            manifest_entry_count: count + 1,
            root_authentication: Some(root_authentication_record_for_bytes(&superblock, Some(&manifest))),
        };
        let draft = EncodedTransaction { root, manifest, rows: record };
        let signed = sign_root_commit(&draft.root, auth).unwrap();
        let prior = AuthenticatedPredecessor {
            root_code: RootAuthenticationCode::ZERO,
            manifest: decode_indexed_transaction_manifest(&draft.manifest).unwrap(),
            pages: VerifiedPages::default(),
        };
        let mut batch = PoolTransactionMetadataBatch::new(&pool);
        batch.pending.insert(superblock_key, superblock);
        manifest_pages::write(keyspace, tx, &draft.manifest, None, |key, page| {
            batch.put_transaction_metadata(key, page)
        }).unwrap();
        let ValidatedSuccessor { pages, .. } = validate_staged_runtime_successor(
            &batch, dataset, &draft, &signed, auth, &prior,
        ).unwrap();
        assert!(pages.len() >= 3);
        let key = *pages.iter().next().unwrap();
        let body = batch.pending.remove(&key).unwrap();
        assert!(matches!(
            validate_staged_runtime_successor(&batch, dataset, &draft, &signed, auth, &prior),
            Err(FileSystemError::CorruptState {
                reason: "filesystem transaction manifest page is missing"
            })
        ));
        let mut changed = body.clone();
        changed[44] ^= 1;
        batch.pending.insert(key, changed);
        assert!(matches!(
            validate_staged_runtime_successor(&batch, dataset, &draft, &signed, auth, &prior),
            Err(FileSystemError::CorruptState {
                reason: "prepared filesystem transaction manifest differs from the signed bytes"
            })
        ));
        batch.pending.insert(key, body);
        assert!(validate_staged_runtime_successor(&batch, dataset, &draft, &signed, auth, &prior).is_ok());

        let mut observed = Vec::new();
        let marker = batch.pending[&keyspace.transaction_manifest(tx)].clone();
        let selected = manifest_pages::read(marker, tx, Some(count + 1), |p| {
            Ok(batch.pending.get(&p.key(keyspace)).cloned())
        }, |page, range| observed.push((page, range))).unwrap();
        let kept_start = manifest_pages::row_range(observed[1].1.clone()).start;
        let prior = AuthenticatedPredecessor {
            root_code: RootAuthenticationCode::ZERO,
            manifest: decode_indexed_transaction_manifest(&selected).unwrap(),
            pages: VerifiedPages::from_authenticated(selected, observed),
        };
        let (old_first, old_second) = (&draft.rows.entries[0], &draft.rows.entries[1]);
        let run = |first: TransactionManifestEntry, second: TransactionManifestEntry| {
            let mut rows = draft.rows.clone();
            let tx = rows.transaction_id + 1;
            rows.transaction_id = tx;
            rows.entries[0] = first;
            rows.entries[1] = second;
            rows.entries.last_mut().unwrap().object_key = keyspace.transaction_superblock(tx);
            let manifest = encode_transaction_manifest(&rows);
            let root = RootCommitRecord {
                slot: root_slot_for_transaction(tx),
                transaction_id: tx,
                manifest_checksum: checksum64(&manifest),
                root_authentication: Some(root_authentication_record_for_bytes(
                    &batch.pending[&superblock_key], Some(&manifest),
                )),
                ..draft.root.clone()
            };
            let mut successor = PoolTransactionMetadataBatch::new(&pool);
            successor.put_transaction_metadata(keyspace.transaction_superblock(tx), &batch.pending[&superblock_key]).unwrap();
            manifest_pages::write(keyspace, tx, &manifest, Some(&prior.pages), |key, page| {
                successor.put_transaction_metadata(key, page)
            }).unwrap();
            let signed = sign_root_commit(&root, auth).unwrap();
            let next = EncodedTransaction { root, manifest, rows };
            validate_staged_runtime_successor(&successor, dataset, &next, &signed, auth, &prior)
                .map(|validated| (validated.keys, next.manifest))
        };
        let retained = &draft.rows.entries[kept_start];
        let (keys, manifest) = run(old_second.clone(), old_first.clone()).unwrap();
        assert!(keys.kept.contains_key(&kept_start));
        assert!(keys.changed.len() < count as usize);
        assert_eq!(keys.position(&prior.manifest, old_first.object_key), Some(1));
        let full = decode_indexed_transaction_manifest(&manifest).unwrap();
        for entry in &draft.rows.entries {
            assert_eq!(keys.position(&prior.manifest, entry.object_key), full.position(entry.object_key));
        }
        assert_eq!(superseded_transaction_metadata(&prior.manifest, &keys).collect::<Vec<_>>(), [superblock_key]);
        for duplicate in [old_second, retained] {
            assert!(matches!(run(duplicate.clone(), old_second.clone()), Err(FileSystemError::Decode {
                reason: "duplicate manifest object key", ..
            })));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fused_manifest_keeps_the_content_span_and_refuses_an_unplaced_change() {
        use crate::{LocalFileSystem, RecoveryPolicy};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

        let dir = tempfile::tempdir().unwrap();
        let devices = [dir.path().join("member.img")];
        std::fs::File::create(&devices[0])
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let auth = RootAuthenticationKey::demo_key();
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            dir.path(),
            &devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            StoreOptions::default(),
            auth,
            RecoveryPolicy::default(),
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs.create_file("/data", 0o640).unwrap();
        fs.write_file("/data", 0, &vec![0xa7; content_chunk_size() as usize + 1])
            .unwrap();
        fs.sync_all().unwrap();
        fs.create_file("/empty", 0o600).unwrap();
        fs.sync_all().unwrap();

        let runtime = fs.pool_runtime();
        let id = tidefs_pool_runtime::ROOT_DATASET_ID;
        let (prior, _) = load_authenticated_runtime_manifest(runtime, id, auth).unwrap();
        let (mut candidate, recovered_root) =
            crate::recovery::load_canonical_committed_state_for_dataset(runtime, id, auth).unwrap();
        assert_eq!(
            candidate.committed_inode_keys,
            fs.filesystem.state.committed_inode_keys
        );
        assert_eq!(
            candidate.committed_directory_keys,
            fs.filesystem.state.committed_directory_keys
        );
        let selected = decode_root_commit(
            &runtime
                .load_dataset_root(id, DatasetRootKind::Filesystem)
                .unwrap(),
        )
        .unwrap()
        .summary();
        assert_eq!(recovered_root.summary(), selected);
        let data = fs.stat("/data").unwrap();
        let empty = fs.stat("/empty").unwrap();
        let keyspace = FilesystemObjectKeyspace::new(id);
        let data_key = candidate.committed_inode_keys[&data.inode_id];
        let empty_key = candidate.committed_inode_keys[&empty.inode_id];
        let original = &prior.manifest;
        let old_span = original.content_entries(&data, data_key, keyspace).unwrap();
        assert!(
            old_span.len() > 1,
            "fixture must exercise inherited chunk entries"
        );
        let tx = next_mounted_commit_transaction_id(candidate.generation, &selected).unwrap();
        let stage = |state: &FileSystemState| {
            stage_state_with_pool_at_transaction(
                runtime.pool(),
                state,
                TransactionIdentity::VacantRingSuccessor(tx),
                auth,
                Some(&prior),
                None,
                false,
                false,
            )
        };
        let (prepared, _) = stage(&candidate).unwrap();
        assert!(prepared.writes.inodes.is_empty());
        assert!(prepared.writes.directories.is_empty());
        let index = prepared.successor_keys.as_ref().unwrap();
        let new = &prepared.manifest_rows.entries;
        let data_position = index.position(original, old_span[0].object_key).unwrap();
        let data_end = index.position(original, data_key).unwrap();
        assert_eq!(&new[data_position..data_end], old_span);
        let empty_position = index.position(original, empty_key).unwrap();
        assert_eq!(new.get(empty_position), original.entry(empty_key));

        let frontier = runtime.pool().raw_member_next_records();
        let root = *runtime.dataset_root(id).unwrap();
        let changed = std::sync::Arc::make_mut(&mut candidate.inodes)
            .get_mut(&data.inode_id)
            .unwrap();
        changed.data_version += 1;
        let missing_key = keyspace.content(changed.inode_id, changed.data_version);
        // Even a divergent row not flagged dirty may not inherit content.
        assert!(!candidate.dirty_inodes.contains(&data.inode_id));
        assert!(
            matches!(stage(&candidate), Err(FileSystemError::ReceiptAuthorityMissing { object_key, .. }) if object_key == missing_key)
        );
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        assert_eq!(runtime.dataset_root(id), Some(&root));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_reopens_only_the_selected_filesystem_root() {
        signed_serial_rebake_cold_open(RebakeCase::Select);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_quote_funds_both_seals_and_selection() {
        signed_serial_rebake_cold_open(RebakeCase::ColdQuote);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_preserves_grouped_extent_page() {
        signed_serial_rebake_cold_open(RebakeCase::GroupedExtents);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn grouped_extent_checkpoint_keeps_only_an_exact_unchanged_group() {
        check_grouped_extent_growth(false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn grouped_extent_growth_issues_a_receipt_for_a_vacant_sibling_key() {
        check_grouped_extent_growth(true);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ordinary_checkpoint_packs_new_small_maps_and_keeps_exact_groups_live() {
        use crate::recovery::load_canonical_committed_state_for_dataset as load;
        use crate::{LocalFileSystem, RecoveryPolicy};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        use tidefs_pool_runtime::ROOT_DATASET_ID;

        let dir = tempfile::tempdir().unwrap();
        let devices = [dir.path().join("member.img")];
        std::fs::File::create(&devices[0]).unwrap().set_len(96 << 20).unwrap();
        let id = ROOT_DATASET_ID;
        let auth = RootAuthenticationKey::demo_key();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), &devices, "tidefs", PoolRedundancyPolicy::default(),
                StoreOptions::default(), auth, policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let view = |fs: &LocalFileSystem| {
            let runtime = fs.pool_runtime();
            let (state, root) = load(runtime, id, auth).unwrap();
            let groups: Vec<_> = state.selected_extent_groups.iter().map(|group| {
                let key = group.edge.object_key;
                (
                    key,
                    group.members.clone(),
                    runtime.pool().raw_receipt_identity(DeviceIoClass::Metadata, key).unwrap(),
                )
            }).collect();
            (groups, state.last_extent_map_write_tx, root.transaction_id)
        };
        let mut fs = open(RecoveryPolicy::default());
        fs.set_auto_commit(false).unwrap();
        let mut files = Vec::new();
        for byte in 1..=18 {
            let path = format!("/file{byte:02}");
            let inode = fs.create_file(&path, 0o600).unwrap().inode_id;
            files.push((path, inode, byte));
        }
        fs.sync_all().unwrap();
        assert!(view(&fs).0.is_empty());
        for (path, _, byte) in &files {
            fs.write_file(path, 0, &[*byte; 4096]).unwrap();
        }
        fs.sync_all().unwrap();
        let (groups, births, tx) = view(&fs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups.iter().map(|(_, rows, _)| rows.len()).collect::<Vec<_>>(), [15, 3]);
        for (inode, birth) in files.iter().map(|(_, id, _)| (*id, births[id])) {
            assert_eq!(birth, tx);
            assert_eq!(groups.iter().flat_map(|(_, rows, _)| rows).filter(|(id, _)| *id == inode).count(), 1);
        }

        // The second selection uses the same mounted owner, with no reopen
        // to reconstruct its in-memory group projection.
        fs.create_dir("/guard", 0o700).unwrap();
        fs.sync_all().unwrap();
        let (kept, kept_births, next) = view(&fs);
        assert!(next > tx);
        assert_eq!(kept, groups);
        assert_eq!(kept_births, births);
        fs.close_mounted().unwrap();
        drop(fs);

        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(view(&fs), (groups, births, next));
        for (path, _, byte) in files {
            assert_eq!(fs.read_file(path).unwrap(), [byte; 4096]);
        }
    }

    #[cfg(target_os = "linux")]
    fn check_grouped_extent_growth(retire_standalone: bool) {
        use crate::{LocalFileSystem, RecoveryPolicy};
        use crate::recovery::load_canonical_committed_state_for_dataset as load;
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        use tidefs_pool_runtime::ROOT_DATASET_ID;

        let dir = tempfile::tempdir().unwrap();
        let devices = [dir.path().join("member.img")];
        std::fs::File::create(&devices[0]).unwrap().set_len(64 << 20).unwrap();
        let id = ROOT_DATASET_ID;
        let keyspace = FilesystemObjectKeyspace::new(id);
        let auth = RootAuthenticationKey::demo_key();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(), &devices, "tidefs", PoolRedundancyPolicy::default(),
                StoreOptions::default(), auth, policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let selected = |runtime: &PoolRuntime| {
            let (state, root) = load(runtime, id, auth).unwrap();
            let (_, rows, _) = crate::recovery::read_pool_authenticated_transaction_manifest(
                runtime.pool(), &root, auth, keyspace,
            ).unwrap();
            let maps: Vec<_> = rows.entries.into_iter()
                .filter(|row| row.role == TransactionManifestObjectRole::TransactionExtentMap)
                .collect();
            (maps, state.last_extent_map_write_tx, root.transaction_id)
        };
        let mut fs = open(RecoveryPolicy::default());
        for (path, byte) in [("/first", 0x31), ("/other", 0x32)] {
            fs.create_file(path, 0o600).unwrap();
            fs.write_file(path, 0, &[byte; 4096]).unwrap();
        }
        fs.sync_all().unwrap();
        let (key, page, receipt) = publish_grouped_extent_fixture(
            fs.pool_runtime_mut("seed grouped checkpoint").unwrap(), keyspace, auth, 2,
        );
        let (before, births, tx) = selected(fs.pool_runtime());
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].object_key, key);
        fs.close_mounted().unwrap();
        drop(fs);

        let mut fs = open(RecoveryPolicy::default());
        fs.create_dir("/newdir", 0o700).unwrap();
        fs.sync_all().unwrap();
        let (after, after_births, after_tx) = selected(fs.pool_runtime());
        assert!(after_tx > tx);
        assert_eq!(after, before);
        assert_eq!(after_births, births);
        let pool = fs.pool_runtime().pool();
        assert_eq!(pool.raw_receipt_identity(DeviceIoClass::Metadata, key), Some(receipt));
        assert_eq!(get_pool_transaction_metadata(pool, key).unwrap(), Some(page.clone()));

        let first = fs.stat("/first").unwrap().inode_id;
        let peer = fs.stat("/other").unwrap().inode_id;
        let member = crate::extent_map_group_wire::member(&page, peer.get()).unwrap();
        let peer_key = crate::transaction_extent_map::object_key(keyspace, member.bytes);
        let class = DeviceIoClass::Metadata;
        let peer_receipt = pool.raw_receipt_identity(class, peer_key).unwrap();
        if retire_standalone {
            // Neither selected root reaches the old standalone body. Retire
            // it through the Pool rather than corrupting the selected page.
            let pool = fs.pool_runtime_mut("retire standalone grouped sibling fixture").unwrap().pool_mut();
            assert!(pool.delete(class, peer_key).unwrap());
            pool.sync_all().unwrap();
            fs.close_mounted().unwrap();
            drop(fs);
            fs = open(RecoveryPolicy::default());
            let pool = fs.pool_runtime().pool();
            assert!(pool.prepublication_metadata_keys_are_vacant([peer_key]).unwrap());
            assert_eq!(pool.raw_receipt_identity(class, peer_key), None);
            assert_eq!(selected(fs.pool_runtime()).0, before);
        }
        fs.write_file("/first", 128 << 10, &[0x33; 4096]).unwrap();
        fs.sync_all().unwrap();
        let (changed, changed_births, changed_tx) = selected(fs.pool_runtime());
        assert!(changed_tx > after_tx);
        assert!(!changed.iter().any(|row| row.object_key == key));
        assert_eq!(changed.len(), 2);
        assert_eq!(changed_births[&peer], births[&peer]);
        assert_eq!(changed_births[&first], changed_tx);
        assert!(changed.iter().any(|row| row.object_key == peer_key));
        let pool = fs.pool_runtime().pool();
        assert_eq!(get_pool_transaction_metadata(pool, peer_key).unwrap().as_deref(), Some(member.bytes));
        let selected_receipt = pool.raw_receipt_identity(DeviceIoClass::Metadata, peer_key).unwrap();
        if retire_standalone {
            assert_ne!(selected_receipt, peer_receipt);
        } else {
            assert_eq!(selected_receipt, peer_receipt);
        }
        fs.close_mounted().unwrap();
        drop(fs);

        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(selected(fs.pool_runtime()).0, changed);
        assert_eq!(fs.pool_runtime().pool().raw_receipt_identity(DeviceIoClass::Metadata, peer_key),
            Some(selected_receipt));
        assert_eq!(fs.read_file("/other").unwrap(), [0x32; 4096]);
        let bytes = fs.read_file("/first").unwrap();
        assert_eq!(&bytes[..4096], &[0x31; 4096]);
        assert_eq!(&bytes[128 << 10..], &[0x33; 4096]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn grouped_extent_unlink_graph_reopens_at_the_selected_root() {
        use crate::extent_map_group_wire::{self as group, Removal};
        use crate::recovery::load_canonical_committed_state_for_dataset as load;
        use crate::transaction_extent_map::{decode, object_key};
        use crate::{LocalFileSystem, RecoveryPolicy, SpaceDelta};
        use std::os::unix::fs::FileExt;
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        use tidefs_pool_runtime::ROOT_DATASET_ID;

        for members in [2, 3] {
            let dir = tempfile::tempdir().unwrap();
            let devices = [dir.path().join("member.img")];
            std::fs::File::create(&devices[0]).unwrap().set_len(64 << 20).unwrap();
            let auth = RootAuthenticationKey::demo_key();
            let id = ROOT_DATASET_ID;
            let keyspace = FilesystemObjectKeyspace::new(id);
            let role = TransactionManifestObjectRole::TransactionExtentMap;
            let io = DeviceIoClass::Metadata;
            let try_open = |policy| {
                let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                    dir.path(), &devices, "tidefs", PoolRedundancyPolicy::default(),
                    StoreOptions::default(), auth, policy,
                )?;
                fs.stop_background_scheduler();
                Ok::<_, FileSystemError>(fs)
            };
            let open = |policy| try_open(policy).unwrap();
            let mut fs = open(RecoveryPolicy::default());
            let mut inodes = Vec::new();
            for i in 0..members {
                let path = format!("/file{i}");
                inodes.push(fs.create_file(&path, 0o600).unwrap().inode_id);
                fs.write_file(&path, 0, &[0x30 + i as u8; 4096]).unwrap();
            }
            fs.sync_all().unwrap();
            let victim = inodes[0];
            let (page_key, page, page_receipt) = publish_grouped_extent_fixture(
                fs.pool_runtime_mut("seed grouped unlink graph").unwrap(), keyspace, auth, members,
            );
            let predecessor = *fs.pool_runtime().dataset_root(id).unwrap();
            let (old, root) = load(fs.pool_runtime(), id, auth).unwrap();
            let outcome = group::removal(&page, victim.get()).unwrap();
            let body = match outcome {
                Removal::Standalone(bytes) => bytes.to_vec(),
                Removal::Group { count, prefix, suffix } => {
                    [group::MAGIC.as_slice(), &count, prefix, suffix].concat()
                }
            };
            let survivor_key = object_key(keyspace, &body);
            let prior_receipt = fs.pool_runtime().pool().raw_receipt_identity(io, survivor_key);
            assert_eq!(prior_receipt.is_some(), members == 2);

            // Use the ordinary namespace edit to construct the candidate but
            // keep it unselected. Replace only the draft's flattened maps.
            fs.set_auto_commit(false).unwrap();
            fs.begin_transaction().unwrap();
            fs.unlink("/file0").unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&predecessor));
            let accounting = fs.prepare_checkpoint_accounting(SpaceDelta::default()).unwrap();
            fs.filesystem.state.space_accounting = accounting;
            let tx = next_mounted_commit_transaction_id(fs.filesystem.state.generation, &root.summary()).unwrap();
            let (draft, mut batch) = stage_state_with_pool_at_transaction(
                fs.pool_runtime().pool(), &fs.filesystem.state,
                TransactionIdentity::VacantRingSuccessor(tx), auth, None, None, false,
                false,
            ).unwrap();
            let tx = draft.signed.transaction_id;
            let mut manifest = draft.manifest_rows;
            let discard: BTreeSet<_> = manifest.entries.iter().filter(|row| row.role == role)
                .map(|row| row.object_key).collect();
            assert_eq!(discard.len(), members - 1);
            let map_position = manifest.entries.iter().position(|row| row.role == role).unwrap();
            manifest.entries.retain(|row| row.role != role);
            manifest.entries.insert(map_position, TransactionManifestEntry {
                role, object_key: survivor_key, checksum: checksum64(&body),
            });
            let manifest_key = keyspace.transaction_manifest(tx);
            let sb_key = keyspace.transaction_superblock(tx);
            let sb = &batch.iter().find(|(key, _)| *key == sb_key).unwrap().1;
            let transcript = encode_transaction_manifest(&manifest);
            let signed = sign_root_commit(&RootCommitRecord {
                manifest_checksum: checksum64(&transcript),
                manifest_entry_count: manifest.entries.len() as u64,
                root_authentication: Some(root_authentication_record_for_bytes(sb, Some(&transcript))),
                ..draft.signed
            }, auth).unwrap();
            batch.retain(|(key, _)| *key != manifest_key && !discard.contains(key));
            if prior_receipt.is_none() {
                batch.push((survivor_key, body.clone()));
            }
            batch.push((manifest_key, transcript));
            let pool = fs.pool_runtime_mut("stage grouped unlink graph").unwrap().pool_mut();
            pool.put_prepublication_metadata_batch(&batch).unwrap();
            pool.sync_all().unwrap();
            let receipt = pool.raw_receipt_identity(io, survivor_key).unwrap();
            if let Some(prior) = prior_receipt {
                assert_eq!(receipt, prior);
            }
            fs.fence_external_mutation_authority();
            drop(fs);

            let fs = open(RecoveryPolicy::ReadOnly);
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&predecessor));
            assert_eq!(fs.read_file("/file0").unwrap(), [0x30; 4096]);
            assert_eq!(load(fs.pool_runtime(), id, auth).unwrap().0.last_extent_map_write_tx,
                old.last_extent_map_write_tx);
            drop(fs);

            let mut fs = open(RecoveryPolicy::default());
            let runtime = fs.pool_runtime_mut("select grouped unlink graph").unwrap();
            let selected = runtime.publish_dataset_root(id, DatasetRootKind::Filesystem,
                signed.generation, &encode_root_commit(&signed)).unwrap();
            fs.close_mounted().unwrap();
            drop(fs);

            let fs = open(RecoveryPolicy::ReadOnly);
            let runtime = fs.pool_runtime();
            assert_eq!(runtime.dataset_root(id), Some(&selected));
            assert!(matches!(fs.stat("/file0"), Err(FileSystemError::NotFound { .. })));
            let (after, root) = load(runtime, id, auth).unwrap();
            let (_, rows, _) = crate::recovery::read_pool_authenticated_transaction_manifest(
                runtime.pool(), &root, auth, keyspace,
            ).unwrap();
            let map_rows: Vec<_> = rows.entries.iter().filter(|row| row.role == role).collect();
            assert_eq!(map_rows.len(), 1);
            assert_eq!(map_rows[0].object_key, survivor_key);
            assert_eq!(get_pool_transaction_metadata(runtime.pool(), survivor_key).unwrap(), Some(body.clone()));
            assert_eq!(runtime.pool().raw_receipt_identity(io, survivor_key), Some(receipt));
            assert_eq!(runtime.pool().raw_receipt_identity(io, page_key), Some(page_receipt));
            assert_eq!(get_pool_transaction_metadata(runtime.pool(), page_key).unwrap(), Some(page));
            assert!(!after.last_extent_map_write_tx.contains_key(&victim));
            for (i, inode) in inodes.iter().enumerate().skip(1) {
                assert_eq!(after.last_extent_map_write_tx[inode], old.last_extent_map_write_tx[inode]);
                assert_eq!(fs.read_file(format!("/file{i}")).unwrap(), [0x30 + i as u8; 4096]);
            }
            if members == 2 {
                assert_eq!(decode(&body).unwrap().0, (inodes[1], old.last_extent_map_write_tx[&inodes[1]]));
            }

            // Damage only the selected replacement; the old group is still
            // present and must not serve as a fallback.
            let offset = runtime.pool().raw_primary_store().location_of(survivor_key).unwrap().payload_offset;
            drop(fs);
            let member = std::fs::OpenOptions::new().read(true).write(true).open(&devices[0]).unwrap();
            let mut first = [0];
            member.read_exact_at(&mut first, offset).unwrap();
            member.write_all_at(&[first[0] ^ 1], offset).unwrap();
            member.sync_data().unwrap();
            assert!(try_open(RecoveryPolicy::ReadOnly).is_err());
            member.write_all_at(&first, offset).unwrap();
            member.sync_data().unwrap();
            drop(member);
            let restored = open(RecoveryPolicy::ReadOnly);
            assert_eq!(restored.pool_runtime().dataset_root(id), Some(&selected));
            assert_eq!(restored.pool_runtime().pool().raw_receipt_identity(io, survivor_key), Some(receipt));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "creates disposable exported member images for nested native QA"]
    fn seed_exported_grouped_native_unlink_members() {
        use crate::{LocalFileSystem, RecoveryPolicy, SharedPoolDatasetOwner};
        use std::{fs::OpenOptions, os::unix::fs::FileExt, path::PathBuf};
        use tidefs_dataset_lifecycle::{DatasetFlags, SyncGuarantee};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        use tidefs_pool_import::{
            create::{PoolCreateConfig, PoolCreator, RedundancyPolicy},
            pool_export,
        };
        use tidefs_types_pool_label_core::{decode_label, PoolState, POOL_LABEL_SIZE};

        let parent = PathBuf::from(std::env::var_os("TIDEFS_GROUPED_QA_OUTPUT").unwrap());
        let output = tempfile::Builder::new().prefix("grouped-native-").tempdir_in(parent).unwrap();
        // Match the native QEMU runner's public QA key, not a deployment key.
        let auth = RootAuthenticationKey::from_bytes32([0x42; 32]);
        for count in [2, 3] {
            let dir = output.path().join(format!("members-{count}"));
            std::fs::create_dir(&dir).unwrap();
            let devices = [dir.join("member.img")];
            OpenOptions::new().write(true).create_new(true).open(&devices[0]).unwrap()
                .set_len(96 << 20).unwrap();
            let created = PoolCreator::create_pool(&devices, &PoolCreateConfig {
                pool_name: "nativeqa".into(),
                pool_guid: None,
                redundancy: RedundancyPolicy::replicated(1),
                encryption_key: None,
                clustered: false,
            }).unwrap();
            let mut primary = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &dir, &devices, "nativeqa", PoolRedundancyPolicy::default(),
                StoreOptions::default(), auth, RecoveryPolicy::default(),
            ).unwrap();
            primary.stop_background_scheduler();
            let id = DatasetId::from_bytes([count as u8; 16]);
            primary.create_filesystem_dataset(
                "home", id, Vec::new(), DatasetFlags::default_create(), SyncGuarantee::Local,
            ).unwrap();
            let primary = SharedPoolDatasetOwner::new(primary);
            let child = primary.attach_filesystem("home", false).unwrap();
            let mut fs = child.borrow_mut();
            fs.set_auto_commit(false).unwrap();
            fs.begin_transaction().unwrap();
            for i in 0..count {
                let path = format!("/file{i}");
                fs.create_file(&path, 0o600).unwrap();
                fs.write_file(&path, 0, &[0x30 + i as u8; 4096]).unwrap();
            }
            fs.commit_transaction().unwrap();
            fs.sync_all().unwrap();
            let keyspace = FilesystemObjectKeyspace::new(id);
            let runtime = fs.pool_runtime_mut("seed exported grouped native QA").unwrap();
            publish_grouped_extent_fixture(runtime, keyspace, auth, count);
            let guid = runtime.pool().pool_guid();
            drop(fs);
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            assert_eq!(guid, created.pool_guid);
            pool_export(&devices, &dir.join("locks"), guid, "nativeqa", false).unwrap();
            let member = std::fs::File::open(&devices[0]).unwrap();
            let capacity = member.metadata().unwrap().len();
            let mut leading = [0; 4096];
            let mut trailing = [0; 4096];
            member.read_exact_at(&mut leading, 0).unwrap();
            member.read_exact_at(&mut trailing, capacity - POOL_LABEL_SIZE as u64).unwrap();
            assert_eq!(leading, trailing);
            let label = decode_label(&leading).unwrap();
            assert_eq!(label.pool_guid, created.pool_guid);
            assert_eq!(label.pool_state, PoolState::Exported);
            assert_eq!(label.device_capacity_bytes, capacity);
            assert_eq!(label.system_area_pointer + label.system_area_size, 270_336);
        }
        println!("GROUPED_NATIVE_QA_OUTPUT={}", output.keep().display());
    }

    // Seed only the fixture. The mounted writer still emits standalone maps.
    #[cfg(target_os = "linux")]
    fn publish_grouped_extent_fixture(
        runtime: &mut PoolRuntime,
        keyspace: FilesystemObjectKeyspace,
        auth: RootAuthenticationKey,
        count: usize,
    ) -> (ObjectKey, Vec<u8>, tidefs_local_object_store::pool::RawReceiptIdentity) {
        use crate::transaction_extent_map::{encode_group, object_key};
        let id = keyspace.dataset_id();
        let (_, prior) = crate::recovery::load_canonical_committed_state_for_dataset(runtime, id, auth).unwrap();
        let (superblock, mut manifest, _) = crate::recovery::read_pool_authenticated_transaction_manifest(
            runtime.pool(), &prior, auth, keyspace,
        ).unwrap();
        let role = TransactionManifestObjectRole::TransactionExtentMap;
        let members: Vec<_> = manifest.entries.iter().filter(|row| row.role == role).map(|row| {
            get_pool_transaction_metadata(runtime.pool(), row.object_key).unwrap().unwrap()
        }).collect();
        assert_eq!(members.len(), count);
        let bodies: Vec<_> = members.iter().map(Vec::as_slice).collect();
        let page = encode_group(&bodies).unwrap();
        let page_key = object_key(keyspace, &page);
        let index = manifest.entries.iter().position(|row| row.role == role).unwrap();
        manifest.entries.retain(|row| row.role != role);
        manifest.entries.insert(index, TransactionManifestEntry {
            role, object_key: page_key, checksum: checksum64(&page),
        });
        let tx = next_mounted_commit_transaction_id(prior.generation, &prior.summary()).unwrap();
        manifest.transaction_id = tx;
        let mut batch = vec![(page_key, page.clone())];
        for row in &mut manifest.entries {
            if row.role == TransactionManifestObjectRole::TransactionSuperblock {
                row.object_key = keyspace.transaction_superblock(tx);
            } else if row.role == TransactionManifestObjectRole::TransactionSnapshotCatalogEntry {
                let bytes = get_pool_transaction_metadata(runtime.pool(), row.object_key).unwrap().unwrap();
                let snapshot = decode_snapshot_record(&bytes).unwrap();
                row.object_key = keyspace.transaction_snapshot(tx, &snapshot.name);
                batch.push((row.object_key, bytes));
            }
        }
        let transcript = encode_transaction_manifest(&manifest);
        let root = sign_root_commit(&RootCommitRecord {
            slot: root_slot_for_transaction(tx), transaction_id: tx,
            manifest_checksum: checksum64(&transcript), manifest_entry_count: manifest.entries.len() as u64,
            root_authentication: Some(root_authentication_record_for_bytes(&superblock, Some(&transcript))),
            ..prior
        }, auth).unwrap();
        batch.push((keyspace.transaction_superblock(tx), superblock));
        batch.push((keyspace.transaction_manifest(tx), transcript));
        runtime.pool_mut().put_prepublication_metadata_batch(&batch).unwrap();
        runtime.publish_dataset_root(id, DatasetRootKind::Filesystem, root.generation, &encode_root_commit(&root)).unwrap();
        let birth = runtime.pool().raw_receipt_identity(DeviceIoClass::Metadata, page_key).unwrap();
        (page_key, page, birth)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_preserves_prepared_inode_floor() {
        signed_serial_rebake_cold_open(RebakeCase::PreparedInodeFloor);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_preserves_selected_reclaim_debt() {
        signed_serial_rebake_cold_open(RebakeCase::ReclaimDebt);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_refuses_covered_intent_head() {
        signed_serial_rebake_cold_open(RebakeCase::CoveredIntentHead);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_refuses_orphan_index() {
        signed_serial_rebake_cold_open(RebakeCase::OrphanIndex);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_refuses_zero_link_inode_without_index() {
        signed_serial_rebake_cold_open(RebakeCase::ZeroLinkWithoutIndex);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cold_open_refuses_late_inherited_damage() {
        signed_serial_rebake_cold_open(RebakeCase::LateDamage);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_refuses_after_foreground_fsync() {
        signed_serial_rebake_cold_open(RebakeCase::ForegroundFsync);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_cancelled_worker_holds_slot_until_collected() {
        signed_serial_rebake_cold_open(RebakeCase::Cancel);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_refuses_a_reborn_source_after_copy() {
        signed_serial_rebake_cold_open(RebakeCase::SourceReborn);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a Linux member with one injected staging fdatasync failure"]
    fn signed_serial_rebake_failed_dependency_barrier_requires_reopen() {
        signed_serial_rebake_cold_open(RebakeCase::DependencyBarrier);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_refuses_damaged_canonical_predecessor_before_staging() {
        signed_serial_rebake_cold_open(RebakeCase::CanonicalDamage);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_validation_cannot_replenish_source_credit() {
        signed_serial_rebake_cold_open(RebakeCase::ValidationReadShort);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_refuses_a_short_staging_barrier_grant_before_copy() {
        signed_serial_rebake_cold_open(RebakeCase::StagingBarrierShort);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_refuses_a_short_commit_write_grant_before_copy() {
        signed_serial_rebake_cold_open(RebakeCase::CommitWriteShort);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_refuses_a_short_commit_barrier_grant_before_copy() {
        signed_serial_rebake_cold_open(RebakeCase::CommitBarrierShort);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_discards_ready_result_on_foreground_demand() {
        signed_serial_rebake_cold_open(RebakeCase::DemandAtCollection);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_refuses_a_reborn_staged_layout_during_signing() {
        signed_serial_rebake_cold_open(RebakeCase::StagedLayoutReborn);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn signed_serial_rebake_keeps_views_when_validated_birth_changes() {
        signed_serial_rebake_cold_open(RebakeCase::ValidatedBirthReborn);
    }

    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RebakeCase {
        Select,
        ColdQuote,
        GroupedExtents,
        PreparedInodeFloor,
        ReclaimDebt,
        CoveredIntentHead,
        OrphanIndex,
        ZeroLinkWithoutIndex,
        LateDamage,
        ForegroundFsync,
        Cancel,
        SourceReborn,
        DependencyBarrier,
        CanonicalDamage,
        ValidationReadShort,
        StagingBarrierShort,
        CommitWriteShort,
        CommitBarrierShort,
        DemandAtCollection,
        StagedLayoutReborn,
        ValidatedBirthReborn,
    }

    #[cfg(target_os = "linux")]
    fn signed_serial_rebake_cold_open(case: RebakeCase) {
        let damage_after_validation = case == RebakeCase::LateDamage;
        use std::os::unix::fs::FileExt;
        use std::sync::Arc;

        use crate::content::MountedContentReadAuthority;
        use crate::recovery::bounded_rebake::{
            try_select_and_install_file, ExactChunkSource, Grant, MoveCredit, PreparationLane, PreparationResult,
            PreparedChunkMove, SignedSuccessor, SourceInode, Validated,
        };
        use tidefs_local_object_store::worker_budget::WorkerBudget;
        use tidefs_pool_runtime::{FilesystemReplacementOutcome, ReplacementCommitCredit, ReplacementReadCredit};
        use crate::recovery::{
            load_state_from_transaction_pool_for_dataset,
        };
        use crate::{
            LocalFileSystem, LocalFileSystemOpenConfig, MemberReadPlan, RecoveryPolicy,
            SharedPoolDatasetOwner,
        };
        use tidefs_dataset_lifecycle::{DatasetFlags, SyncGuarantee};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        use tidefs_pool_runtime::ROOT_DATASET_ID;

        let dir = tempfile::tempdir().unwrap();
        let devices = [if let Some(path) = std::env::var_os("TIDEFS_TEST_SIGNED_REBAKE_MEMBER") {
            use std::os::unix::fs::FileTypeExt;
            let path = std::path::PathBuf::from(path);
            assert!(path.metadata().unwrap().file_type().is_block_device());
            path
        } else {
            let path = dir.path().join("member.img");
            std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
            path
        }];
        // The real-carrier runner supplies a private root-owned two-slot
        // roster. File-backed controls do not depend on host policy.
        let host_slots = std::env::var_os("TIDEFS_TEST_SIGNED_REBAKE_HOST_SLOTS").is_some();
        let worker_budget = || {
            if host_slots { WorkerBudget::new(Some(2)).with_host_slots() }
            else { WorkerBudget::new(Some(1)) }
        };
        let reserve = |budget: &WorkerBudget| {
            if host_slots { budget.try_reserve_optional() } else { budget.try_reserve(1) }
        };
        let auth = RootAuthenticationKey::demo_key();
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(),
                &devices,
                "tidefs",
                PoolRedundancyPolicy::default(),
                StoreOptions { worker_budget: worker_budget(), ..StoreOptions::default() },
                auth,
                policy,
            )
            .unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let id = DatasetId::from_bytes([0x42; 16]);
        let open_child_read_only = || {
            LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            dir.path(), "tidefs", PoolRedundancyPolicy::default(), "child",
            LocalFileSystemOpenConfig {
                options: StoreOptions::default(), allocator_policy: Default::default(),
                root_authentication_key: auth, encryption: None, compression: None,
                log_device_device_path: None, recovery_policy: RecoveryPolicy::ReadOnly,
                block_devices: Some(&devices),
            },
        )
        };
        let mut primary = open(RecoveryPolicy::default());
        primary
            .create_filesystem_dataset(
                "child",
                id,
                Vec::new(),
                DatasetFlags::default_create(),
                SyncGuarantee::Local,
            )
            .unwrap();
        let primary = SharedPoolDatasetOwner::new(primary);
        let mut foreground_guard = vec![0x95; 256 * 1024];
        let mut foreground_inode = None;
        if case == RebakeCase::ForegroundFsync {
            let mut owner = primary.borrow_mut();
            foreground_inode = Some(owner.create_file("/guard", 0o600).unwrap().inode_id);
            owner.write_file("/guard", 0, &foreground_guard).unwrap();
            owner.sync_all().unwrap();
        }
        let child = primary.attach_filesystem("child", false).unwrap();
        let mut fs = child.borrow_mut();
        let chunk_size = content_chunk_size() as usize;
        // Detached fast-path admission requires at least two materialized
        // chunks in one request. Move the first chunk but keep its neighbor.
        let len = 256 * 1024;
        let span = chunk_size.max(len / 2);
        let mut payload = vec![0x6d; span * 2];
        payload[span..].fill(0xa6);
        let payload_start = span - len / 2;
        let offset = (chunk_size + payload_start) as u64;
        let read_expected = &payload[payload_start..payload_start + len];
        fs.create_file("/data", 0o640).unwrap();
        fs.write_file("/data", chunk_size as u64, &payload).unwrap();
        if case == RebakeCase::GroupedExtents {
            fs.create_file("/peer", 0o600).unwrap();
            fs.write_file("/peer", 0, &[0x3c; 4096]).unwrap();
        }
        fs.sync_all().unwrap();
        fs.create_snapshot("hold").unwrap();
        let zero_link = (case == RebakeCase::ZeroLinkWithoutIndex).then(|| {
            let record = fs.create_unlinked_regular_file(crate::ROOT_INODE_ID, 0o600, 0, 0, BTreeMap::new()).unwrap();
            assert_eq!(record.nlink, 0);
            fs.sync_all().unwrap();
            record.inode_id
        });
        let keyspace = FilesystemObjectKeyspace::new(id);
        let reservation = (case == RebakeCase::PreparedInodeFloor).then(|| {
            let link = fs.create_symlink("/link", b"data").unwrap();
            fs.sync_all().unwrap();
            let pool = fs.pool_runtime().pool();
            let key = crate::prepared_inode_reservation_key(keyspace);
            let floor = crate::read_prepared_inode_reservation(pool, keyspace).unwrap();
            let birth = pool.raw_receipt_identity(DeviceIoClass::Metadata, key).unwrap();
            let signed_next = fs.next_inode_id();
            assert!(link.inode_id < signed_next);
            assert!(signed_next.get() < floor, "the selected root must not already account for the floor");
            (floor, birth, signed_next)
        });
        let reclaim = (case == RebakeCase::ReclaimDebt).then(|| {
            let old = fs.stat("/data").unwrap();
            let key = keyspace.content_chunk(old.inode_id, old.data_version, 1);
            let replacement = vec![0x4e; chunk_size];
            fs.write_file("/data", chunk_size as u64, &replacement).unwrap();
            fs.sync_all().unwrap();
            let runtime = fs.pool_runtime();
            let selected = runtime.filesystem_reclaim_index_reference(id)
                .expect("ordinary overwrite selected a reclaim index");
            let debt = crate::reclaim_persistence::load(runtime, keyspace).unwrap().entries();
            let row = debt.iter().find(|(row_key, _)| &row_key.0 == key.as_bytes())
                .copied().expect("overwrite queued the snapshot's old chunk");
            let birth = runtime.pool().raw_receipt_identity(DeviceIoClass::Data, key).unwrap();
            (key, birth, row, selected, debt, replacement)
        });
        let old_inode = fs.stat("/data").unwrap();
        let inode = old_inode.inode_id;
        let grouped = (case == RebakeCase::GroupedExtents).then(|| {
            publish_grouped_extent_fixture(fs.pool_runtime_mut("seed grouped extent fixture").unwrap(), keyspace, auth, 2)
        });
        let old_reference = *fs.pool_runtime().dataset_root(id).unwrap();
        let snapshot_id = crate::snapshot::snapshot_record_dataset_id_for_dataset(
            fs.filesystem.state.snapshots.values().next().unwrap(),
            id,
        );
        let snapshot = fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap();
        let mut expected = vec![0; chunk_size];
        expected.extend_from_slice(&payload);
        let snapshot_bytes = reclaim.as_ref().map(|(_, _, _, _, _, replacement)| {
            let original = expected.clone();
            expected[chunk_size..2 * chunk_size].copy_from_slice(replacement);
            original
        });
        assert_eq!(fs.read_file("/data").unwrap(), expected);
        if matches!(case, RebakeCase::ColdQuote | RebakeCase::GroupedExtents | RebakeCase::PreparedInodeFloor | RebakeCase::CoveredIntentHead
            | RebakeCase::OrphanIndex | RebakeCase::ZeroLinkWithoutIndex | RebakeCase::ReclaimDebt) {
            use std::sync::atomic::AtomicBool;

            use crate::intent_log::{intent_log_requires_commit_after, IntentLog, IntentLogEntryKind, IntentLogRootAnchor};
            use tidefs_pool_import::{pool_export, with_exported_singleton_rebake, ImportError};
            let pool_guid = fs.pool_runtime().pool().pool_guid();
            let pool_name = fs.pool_runtime().pool().name().to_owned();
            drop(fs);
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();

            let locks = dir.path().join("rebake-locks");
            let options = StoreOptions::default();
            let claim = locks.join(pool_guid.iter().map(|b| format!("{b:02x}")).collect::<String>());
            pool_export(&devices, &locks, pool_guid, &pool_name, false).unwrap();
            if case == RebakeCase::CoveredIntentHead {
                // Leave a well-formed raw head on disk, not a dirty mounted
                // owner whose shutdown could consume it before the test.
                let seeded = with_exported_singleton_rebake(&devices[0], &locks, pool_guid, dir.path(), &options, |pool| {
                    let mut runtime = PoolRuntime::open(pool).unwrap();
                    let (_, root) = crate::recovery::load_canonical_committed_state_for_dataset(&runtime, id, auth).unwrap();
                    let anchor = IntentLogRootAnchor::from_committed_root_summary(&root.summary());
                    let store = runtime.pool_mut().raw_primary_store_mut();
                    let mut log = IntentLog::load_for_dataset(store, id).unwrap();
                    assert!(log.is_empty());
                    assert!(log.append(store, IntentLogEntryKind::PressureFallback, anchor.clone(), 0).unwrap());
                    log.flush_and_sync(store).unwrap();
                    assert!(!intent_log_requires_commit_after(&log, &anchor));
                }).unwrap();
                seeded.release.unwrap();
            }
            let side_record = (case == RebakeCase::OrphanIndex).then(|| {
                let mut index = tidefs_orphan_index::OrphanIndex::new();
                assert!(index.insert(inode.get()));
                index.encode_log()
            });
            if side_record.is_some() || zero_link.is_some() {
                let seeded = with_exported_singleton_rebake(&devices[0], &locks, pool_guid, dir.path(), &options, |pool| {
                    let mut runtime = PoolRuntime::open(pool).unwrap();
                    let store = runtime.pool_mut().raw_primary_store_mut();
                    let key = keyspace.orphan_index();
                    if let Some(record) = &side_record {
                        store.append_raw_objects(&[(key, record.as_slice())]).unwrap();
                    } else {
                        // Model the durable gap between the signed root and
                        // its derivative index, without changing the root.
                        store.retire_raw_objects([key]).unwrap();
                    }
                }).unwrap();
                seeded.release.unwrap();
            }
            let label_copies = |path: &std::path::Path| {
                use std::io::{Read, Seek, SeekFrom};
                let size = tidefs_types_pool_label_core::POOL_LABEL_SIZE;
                let mut file = std::fs::File::open(path).unwrap();
                let mut primary = vec![0; size];
                let mut backup = vec![0; size];
                file.read_exact(&mut primary).unwrap();
                file.seek(SeekFrom::End(-(size as i64))).unwrap();
                file.read_exact(&mut backup).unwrap();
                (primary, backup)
            };
            let labels = label_copies(&devices[0]);
            let held = dir.path().join("retained.img");
            let file_backed = std::env::var_os("TIDEFS_TEST_SIGNED_REBAKE_MEMBER").is_none();
            // Independent oracle: rebuild the edges from the strict reader,
            // not the encoder's list of changed rows.
            let selected_edges = |runtime: &PoolRuntime| {
                use crate::ReclaimQueueFamily::{Extent, FilesystemMetadata};
                use TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
                let reference = runtime.dataset_root(id).unwrap();
                let root = decode_root_commit(&runtime.load_dataset_root(id, DatasetRootKind::Filesystem).unwrap()).unwrap();
                let (_, manifest, pages) = crate::recovery::read_pool_authenticated_transaction_manifest(
                    runtime.pool(), &root, auth, keyspace,
                ).unwrap();
                let mut keys = BTreeMap::from([
                    (reference.object_key, FilesystemMetadata),
                    (keyspace.transaction_manifest(root.transaction_id), FilesystemMetadata),
                ]);
                keys.extend(pages.into_iter().map(|key| (key, FilesystemMetadata)));
                keys.extend(manifest.entries.into_iter().map(|row| {
                    let family = match row.role {
                        VersionedContent | VersionedContentChunk => Extent,
                        _ => FilesystemMetadata,
                    };
                    (row.object_key, family)
                }));
                keys
            };
            let mut retirement_check = None;
            let result = with_exported_singleton_rebake(&devices[0], &locks, pool_guid, dir.path(), &options, |pool| {
                assert!(pool.is_offline_rebake());
                assert!(pool.export().is_err(), "offline rebake must not rewrite labels");
                assert!(matches!(with_exported_singleton_rebake(
                    &devices[0], &locks, pool_guid, dir.path(), &options, |_| unreachable!(),
                ), Err(ImportError::AlreadyImported { .. })));
                let mut runtime = PoolRuntime::open(pool).unwrap();
                if file_backed {
                    std::fs::rename(&devices[0], &held).unwrap();
                    std::fs::write(&devices[0], b"not the held member").unwrap();
                }
                assert!(!runtime.pool().has_reserved_replacement_generation());
                let captured = Arc::new(runtime.capture_filesystem_root_replacement(id).unwrap());
                let credit = || MoveCredit {
                    reads: Grant {
                        metadata: ReplacementReadCredit { reads: 64, bytes: 2 << 20 },
                        content: ReplacementReadCredit { reads: 32, bytes: 4 << 20 },
                        control: ReplacementReadCredit { reads: 256, bytes: 2 << 20 },
                        final_read: ReplacementReadCredit { reads: 6, bytes: 64 << 10 },
                    },
                    staging: ReplacementCommitCredit {
                        read: ReplacementReadCredit { reads: 512, bytes: 16 << 20 },
                        writes: 4, write_bytes: 8 << 20, data_barriers: 4,
                    },
                    commit: ReplacementCommitCredit {
                        read: ReplacementReadCredit { reads: 32, bytes: 256 << 10 },
                        writes: 4, write_bytes: 128 << 10, data_barriers: 2,
                    },
                };
                let cancelled = AtomicBool::new(false);
                let frontier = runtime.pool().raw_member_next_records();
                let writes = runtime.pool().stats().total_write_ops;
                let mut short_graph = credit();
                // The selected chunk fits, but the complete predecessor graph does not.
                short_graph.reads.content.reads = 1;
                let mut short = credit();
                // Root, superblock, and manifest fit; the first inode row does not.
                short.reads.metadata.reads = 3;
                for (nomination, grant, reason) in [
                    (inode, short, "source read unavailable within rebake grant"),
                    (inode, short_graph, "rebake read grant cannot cover signed rows"),
                    (InodeId::new(u64::MAX), credit(), "rebake source inode is not in the signed predecessor"),
                ] {
                    let result = ExactChunkSource::capture(&runtime, &captured, grant).unwrap()
                        .prepare(auth, SourceInode::Nomination(nomination), 1, &cancelled);
                    let error = result.err().expect("unfit cold source must not stage");
                    assert!(matches!(error, FileSystemError::CorruptState { reason: actual } if actual == reason), "{error:?}");
                    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                    assert_eq!(runtime.pool().stats().total_write_ops, writes);
                    assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                }
                if case == RebakeCase::ColdQuote || grouped.is_some() {
                    let inherited = grouped.as_ref().map(|(key, _, _)| *key)
                        .unwrap_or_else(|| keyspace.content_chunk(inode, old_inode.data_version, 2));
                    let location = runtime.pool().raw_primary_store().location_of(inherited).unwrap();
                    let member = std::fs::OpenOptions::new().read(true).write(true)
                        .open(if file_backed { &held } else { &devices[0] }).unwrap();
                    let mut byte = [0];
                    member.read_exact_at(&mut byte, location.payload_offset).unwrap();
                    member.write_all_at(&[byte[0] ^ 1], location.payload_offset).unwrap();
                    member.sync_data().unwrap();
                    let damaged = ExactChunkSource::capture(&runtime, &captured, credit()).unwrap()
                        .prepare(auth, SourceInode::Nomination(inode), 1, &cancelled);
                    member.write_all_at(&byte, location.payload_offset).unwrap();
                    member.sync_data().unwrap();
                    assert!(matches!(damaged, Err(FileSystemError::Store(_))));
                    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                    assert_eq!(runtime.pool().stats().total_write_ops, writes);
                    assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                    assert!(!runtime.pool().has_reserved_replacement_generation());
                }
                let prepared = ExactChunkSource::capture(&runtime, &captured, credit()).unwrap()
                    .prepare(auth, SourceInode::Nomination(inode), 1, &cancelled);
                if zero_link.is_some() {
                    assert!(runtime.pool().raw_primary_store().location_of(keyspace.orphan_index()).is_none());
                    assert!(matches!(prepared, Err(FileSystemError::CorruptState {
                        reason: "exported rebake requires no zero-link inodes",
                    })));
                    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                    assert_eq!(runtime.pool().stats().total_write_ops, writes);
                    assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                    assert!(!runtime.pool().has_reserved_replacement_generation());
                    return old_reference;
                }
                let mut prepared = prepared.unwrap();
                if case == RebakeCase::ColdQuote {
                    let before = runtime.pool().stats();
                    let nominated = prepared.displaced_objects().unwrap();
                    let after = runtime.pool().stats();
                    assert_eq!(after.total_read_ops, before.total_read_ops);
                    assert_eq!(after.total_write_ops, before.total_write_ops);
                    retirement_check = Some((selected_edges(&runtime), nominated));
                }
                let mut marker = ReplacementCommitCredit {
                    read: ReplacementReadCredit { reads: 32, bytes: 256 << 10 },
                    writes: 1, write_bytes: 4096, data_barriers: 1,
                };
                let queue_credit = || ReplacementReadCredit { reads: 1024, bytes: 16 << 20 };
                let frontier = runtime.pool().raw_member_next_records();
                if matches!(case, RebakeCase::CoveredIntentHead | RebakeCase::OrphanIndex) {
                    let reason = if case == RebakeCase::CoveredIntentHead {
                        "exported rebake requires an absent intent log head"
                    } else {
                        "exported rebake requires an absent orphan index"
                    };
                    let before = runtime.pool().stats();
                    let credit = marker;
                    eprintln!("exported rebake intent refusal: begin");
                    let outcome = prepared.reserve_cold_receipts(&mut runtime, &mut queue_credit(), &mut marker);
                    eprintln!("exported rebake intent refusal: end");
                    assert!(matches!(outcome, Err(FileSystemError::CorruptState { reason: actual }) if actual == reason));
                    let after = runtime.pool().stats();
                    assert_eq!(after.total_read_ops, before.total_read_ops);
                    assert_eq!(after.total_write_ops, before.total_write_ops);
                    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                    assert_eq!(marker, credit);
                    assert!(!runtime.pool().has_reserved_replacement_generation());
                    assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                    return old_reference;
                }
                assert!(!prepared.reserve_cold_receipts(&mut runtime, &mut queue_credit(), &mut ReplacementCommitCredit {
                    data_barriers: 0, ..marker
                }).unwrap());
                assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                assert!(!runtime.pool().has_reserved_replacement_generation());
                let mut funded_queue = queue_credit();
                if let Some((_, _, _, selected, _, _)) = &reclaim {
                    use tidefs_pool_runtime::filesystem_reclaim_index::{page_key, rows};
                    let index = runtime.filesystem_reclaim_index(id).unwrap().unwrap();
                    let pool = runtime.pool();
                    let index_cost = pool.quote_raw_dependency_read(selected.0, index.len() as u64).unwrap().credit();
                    funded_queue = index_cost;
                    let mut last_page = None;
                    for (count, digest) in rows(&index).unwrap() {
                        let key = page_key(id, digest);
                        let len = (count * crate::ReclaimQueueEntry::ENCODED_SIZE) as u64;
                        let cost = pool.quote_raw_dependency_read(key, len).unwrap().credit();
                        funded_queue.reads += cost.reads;
                        funded_queue.bytes += cost.bytes;
                        last_page = Some(key);
                    }
                    let location = pool.raw_primary_store().location_of(last_page.unwrap()).unwrap();
                    let writes = pool.stats().total_write_ops;
                    let initial_marker = marker;
                    let mut short = ReplacementReadCredit { bytes: funded_queue.bytes - 1, ..funded_queue };
                    assert!(!prepared.reserve_cold_receipts(&mut runtime, &mut short, &mut marker).unwrap());
                    assert_eq!(short, ReplacementReadCredit {
                        reads: funded_queue.reads - index_cost.reads,
                        bytes: funded_queue.bytes - 1 - index_cost.bytes,
                    });
                    assert_eq!(marker, initial_marker);
                    assert!(!runtime.pool().has_reserved_replacement_generation());
                    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                    assert_eq!(runtime.pool().stats().total_write_ops, writes);

                    let member = std::fs::OpenOptions::new().read(true).write(true)
                        .open(if file_backed { &held } else { &devices[0] }).unwrap();
                    let mut byte = [0];
                    member.read_exact_at(&mut byte, location.payload_offset).unwrap();
                    member.write_all_at(&[byte[0] ^ 1], location.payload_offset).unwrap();
                    member.sync_data().unwrap();
                    let mut damaged_credit = funded_queue;
                    let refusal = prepared.reserve_cold_receipts(&mut runtime, &mut damaged_credit, &mut marker);
                    member.write_all_at(&byte, location.payload_offset).unwrap();
                    member.sync_data().unwrap();
                    assert!(!matches!(refusal, Ok(true)), "damaged inherited page admitted the move");
                    assert_eq!(damaged_credit, ReplacementReadCredit::default());
                    assert_eq!(marker, initial_marker);
                    assert_eq!(runtime.pool().stats().total_write_ops, writes);
                    assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                    assert!(!runtime.pool().has_reserved_replacement_generation());
                    assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                }
                assert!(prepared.reserve_cold_receipts(&mut runtime, &mut funded_queue, &mut marker).unwrap());
                if reclaim.is_some() {
                    assert_eq!(funded_queue, ReplacementReadCredit::default());
                }
                assert_eq!((marker.writes, marker.data_barriers), (0, 0));
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));

                let staged = prepared.seal(&mut runtime).unwrap();
                let tx = staged.first_transaction().unwrap();
                let signed = staged.sign(tx).unwrap();
                let root = signed.stage(&mut runtime).unwrap();
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                let (validated, _) = root.prepare_validation(&runtime).unwrap().run(&cancelled, || {});
                assert_eq!(validated.unwrap().select(&mut runtime).unwrap(), FilesystemReplacementOutcome::Selected);
                assert!(!runtime.pool().has_reserved_replacement_generation(), "all quoted receipts were used");
                let successor = *runtime.dataset_root(id).unwrap();
                assert_ne!(successor, old_reference);
                successor

            }).unwrap();
            let successor = result.operation;
            result.release.unwrap();
            assert!(!claim.exists());
            if file_backed {
                assert_eq!(std::fs::read(&devices[0]).unwrap(), b"not the held member");
                std::fs::rename(&held, &devices[0]).unwrap();
            }
            assert_eq!(label_copies(&devices[0]), labels);

            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&successor));
            if let Some((mut prior, nominated)) = retirement_check {
                use crate::ReclaimQueueFamily::Extent;
                let next = selected_edges(fs.pool_runtime());
                let retained_chunk = keyspace.content_chunk(inode, old_inode.data_version, 2);
                assert_eq!(prior.get(&retained_chunk), Some(&Extent));
                assert_eq!(next.get(&retained_chunk), Some(&Extent));
                prior.retain(|key, _| !next.contains_key(key));
                assert_eq!(nominated, prior);
                assert_eq!(nominated.values().filter(|&&family| family == Extent).count(), 2);
            }
            if case == RebakeCase::CoveredIntentHead {
                assert_eq!(successor, old_reference);
                let log = IntentLog::load_for_dataset(fs.pool_runtime().pool().raw_primary_store(), id).unwrap();
                assert_eq!(log.len(), 1);
            }
            if let Some(record) = side_record {
                assert_eq!(successor, old_reference);
                assert_eq!(fs.pool_runtime().pool().raw_primary_store().get(keyspace.orphan_index()).unwrap(), Some(record));
            }
            if let Some(orphan) = zero_link {
                assert_eq!(successor, old_reference);
                assert_eq!(fs.filesystem.state.inodes[&orphan].nlink, 0);
                assert!(fs.pool_runtime().pool().raw_primary_store().location_of(keyspace.orphan_index()).is_none());
            }
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            if let Some((page_key, page, birth)) = grouped {
                assert_eq!(fs.read_file("/peer").unwrap(), [0x3c; 4096]);
                let runtime = fs.pool_runtime();
                let (_, root) = crate::recovery::load_canonical_committed_state_for_dataset(runtime, id, auth).unwrap();
                let (_, rows, _) = crate::recovery::read_pool_authenticated_transaction_manifest(
                    runtime.pool(), &root, auth, keyspace,
                ).unwrap();
                let maps: Vec<_> = rows.entries.iter().filter(|row|
                    row.role == TransactionManifestObjectRole::TransactionExtentMap).collect();
                assert_eq!(maps.len(), 1);
                assert_eq!((maps[0].object_key, maps[0].checksum), (page_key, checksum64(&page)));
                assert_eq!(get_pool_transaction_metadata(runtime.pool(), page_key).unwrap(), Some(page));
                assert_eq!(runtime.pool().raw_receipt_identity(DeviceIoClass::Metadata, page_key), Some(birth));
            }
            if let Some((floor, birth, signed_next)) = reservation {
                assert_ne!(successor, old_reference);
                assert_eq!(fs.read_symlink("/link").unwrap(), b"data");
                // Read-only open does not raise the signed allocator state
                // to the independent writable reservation floor.
                assert_eq!(fs.next_inode_id(), signed_next);
                let pool = fs.pool_runtime().pool();
                let key = crate::prepared_inode_reservation_key(keyspace);
                assert_eq!(pool.raw_receipt_identity(DeviceIoClass::Metadata, key), Some(birth));
                assert_eq!(crate::read_prepared_inode_reservation(pool, keyspace).unwrap(), floor);
                drop(fs);

                let primary = SharedPoolDatasetOwner::new(open(RecoveryPolicy::default()));
                let child = primary.attach_filesystem("child", false).unwrap();
                {
                    let mut writable = child.borrow_mut();
                    assert_eq!(writable.pool_runtime().dataset_root(id), Some(&successor));
                    assert_eq!(writable.next_inode_id(), InodeId::new(floor));
                    assert_eq!(writable.create_file("/after", 0o600).unwrap().inode_id, InodeId::new(floor));
                    writable.sync_all().unwrap();
                }
                primary.detach_filesystem(child).unwrap();
                primary.into_inner().close_mounted().unwrap();
                let fs = open_child_read_only().unwrap();
                assert_eq!(fs.stat("/after").unwrap().inode_id, InodeId::new(floor));
                assert_eq!(fs.read_file("/data").unwrap(), expected);
            } else if let Some((key, birth, row, selected, debt, _)) = reclaim {
                assert_ne!(successor, old_reference);
                let runtime = fs.pool_runtime();
                assert_eq!(runtime.filesystem_reclaim_index_reference(id), Some(selected));
                assert_eq!(crate::reclaim_persistence::load(runtime, keyspace).unwrap().entries(), debt);
                assert_eq!(runtime.pool().raw_receipt_identity(DeviceIoClass::Data, key), Some(birth));
                drop(fs);

                let primary = SharedPoolDatasetOwner::new(open(RecoveryPolicy::default()));
                let child = primary.attach_filesystem("child", false).unwrap();
                let assert_retired = |runtime: &PoolRuntime| {
                    assert!(crate::reclaim_persistence::load(runtime, keyspace).unwrap().get(&row.0).is_none());
                    assert!(runtime.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap().is_none());
                };
                {
                    let mut writable = child.borrow_mut();
                    writable.stop_background_scheduler();
                    writable.drain_local_reclaim_queue_into_store().unwrap();
                    let runtime = writable.pool_runtime();
                    assert_eq!(crate::reclaim_persistence::load(runtime, keyspace).unwrap().get(&row.0), Some(row.1));
                    assert_eq!(runtime.pool().raw_receipt_identity(DeviceIoClass::Data, key), Some(birth));
                    assert_eq!(writable.extract_snapshot_file_from_open_pool("hold", "/data").unwrap(), snapshot_bytes.unwrap());

                    writable.delete_snapshot("hold").unwrap();
                    writable.drain_local_reclaim_queue_into_store().unwrap();
                    assert_retired(writable.pool_runtime());
                    assert_eq!(writable.read_file("/data").unwrap(), expected);
                }
                primary.detach_filesystem(child).unwrap();
                primary.into_inner().close_mounted().unwrap();
                let fs = open_child_read_only().unwrap();
                assert_retired(fs.pool_runtime());
                assert_eq!(fs.read_file("/data").unwrap(), expected);
            }
            return;
        }
        // The setup can reserve an inode and change the canonical Pool
        // root. Finish it before admitting the move on this live owner.
        drop(fs);
        let selector_guard = vec![0x95; 256 * 1024];
        let sibling_root = {
            let mut owner = primary.borrow_mut();
            if matches!(case, RebakeCase::Select | RebakeCase::ValidatedBirthReborn) {
                owner.create_file("/selector-guard", 0o600).unwrap();
                owner.write_file("/selector-guard", 0, &selector_guard).unwrap();
                owner.sync_all().unwrap();
            }
            if case != RebakeCase::ForegroundFsync {
                owner.begin_transaction().unwrap();
                owner.create_file("/pending", 0o600).unwrap();
            }
            *owner.pool_runtime().dataset_root(ROOT_DATASET_ID).unwrap()
        };
        let mut fs = child.borrow_mut();
        let capture_reads = fs.pool_runtime().pool().stats().total_read_ops;
        eprintln!("signed-rebake-source: capture begin");
        let before = Arc::new(fs.pool_runtime().capture_filesystem_root_replacement(id).unwrap());
        eprintln!("signed-rebake-source: capture end");
        assert_eq!(fs.pool_runtime().pool().stats().total_read_ops, capture_reads);
        let reader = MountedContentReadAuthority::for_dataset(fs.pool_runtime().pool(), id);
        let ContentLayout::Chunked(layout) = reader.read_layout(inode, &old_inode).unwrap()
        else {
            panic!("expected a chunked fixture");
        };
        let mut data = layout.chunks.iter().filter(|row| !row.is_hole());
        let source = data.next().expect("chunk to move");
        let neighbor = data.next().expect("inherited chunk");
        assert_ne!(source.chunk_index, 0, "the fixture starts with a hole");
        let inherited_chunk = keyspace.content_chunk(inode, neighbor.data_version, neighbor.chunk_index);
        let inherited_directory = *fs.filesystem.state.committed_directory_keys.values().next()
            .expect("an inherited directory");
        let inode_key = fs.filesystem.state.committed_inode_keys[&inode];
        let source_key = keyspace.content_chunk(inode, source.data_version, source.chunk_index);
        let runtime = fs.pool_runtime_mut("stage serial rebake fixture").unwrap();
        let source_location = runtime.pool().raw_primary_store().location_of(source_key).unwrap();
        let copy_only = Grant {
            metadata: ReplacementReadCredit { reads: 6, bytes: 32 << 10 },
            content: ReplacementReadCredit { reads: 1, bytes: source_location.payload_len },
            control: ReplacementReadCredit { reads: 32, bytes: 32 << 10 },
            final_read: ReplacementReadCredit::default(),
        };
        // One source chunk, then the successor layout and its two chunks.
        // The short case can copy and validate two pairs, but not the third.
        let move_credit = Grant {
            metadata: ReplacementReadCredit { reads: 32, bytes: 2 << 20 },
            content: ReplacementReadCredit {
                reads: if case == RebakeCase::ValidationReadShort { 3 } else { 4 },
                bytes: 2 << 20,
            },
            control: ReplacementReadCredit { reads: 192, bytes: 1 << 20 },
            final_read: ReplacementReadCredit { reads: 6, bytes: 64 << 10 },
        };
        let staging_grant = ReplacementCommitCredit {
            read: ReplacementReadCredit { reads: 512, bytes: 16 << 20 },
            writes: 4, write_bytes: 8 << 20, data_barriers: 4,
        };
        let funded_commit = ReplacementCommitCredit {
            read: ReplacementReadCredit { reads: 32, bytes: 256 << 10 },
            writes: 4, write_bytes: 128 << 10, data_barriers: 2,
        };
        if case == RebakeCase::Select {
            let frontier = runtime.pool().raw_member_next_records();
            let mut changed_inode = old_inode.clone();
            changed_inode.mode ^= 0o040;
            let mut short = copy_only;
            short.content.bytes -= 1;
            eprintln!("signed-rebake-source: clean refusals begin");
            let diagnostic = |reads| MoveCredit { reads, staging: staging_grant, commit: funded_commit };
            for (record, index, reads, reason) in [
                (&changed_inode, source.chunk_index, copy_only, "live inode differs from signed rebake source"),
                (&old_inode, 0, copy_only, "rebake source is a hole"),
                (&old_inode, source.chunk_index, short, "source read unavailable within rebake grant"),
            ] {
                let error = ExactChunkSource::capture(runtime, &before, diagnostic(reads)).unwrap()
                    .prepare(auth, SourceInode::Mounted(record, inode_key), index, &std::sync::atomic::AtomicBool::new(false))
                    .err().expect("unfit source must not stage");
                assert!(matches!(error, FileSystemError::CorruptState { reason: actual } if actual == reason), "{error:?}");
                assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            }
            eprintln!("signed-rebake-source: clean refusals end");
            let member = std::fs::OpenOptions::new().read(true).write(true).open(&devices[0]).unwrap();
            let position = source_location.payload_offset + source_location.payload_len - 1;
            let mut saved = [0];
            member.read_exact_at(&mut saved, position).unwrap();
            member.write_all_at(&[saved[0] ^ 1], position).unwrap();
            member.sync_data().unwrap();
            eprintln!("signed-rebake-source: damaged frame refusal begin");
            let refusal = ExactChunkSource::capture(runtime, &before, diagnostic(copy_only)).unwrap().prepare(
                auth, SourceInode::Mounted(&old_inode, inode_key), source.chunk_index,
                &std::sync::atomic::AtomicBool::new(false),
            );
            eprintln!("signed-rebake-source: damaged frame refusal end");
            member.write_all_at(&saved, position).unwrap();
            member.sync_data().unwrap();
            assert!(matches!(refusal, Err(FileSystemError::Store(_))), "damaged source did not return a Store error");
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
        }
        let mut staging = staging_grant;
        let mut commit = funded_commit;
        let call_short = match case {
            RebakeCase::StagingBarrierShort => { staging.data_barriers = 1; true }
            RebakeCase::CommitWriteShort => { commit.writes = 3; true }
            RebakeCase::CommitBarrierShort => { commit.data_barriers = 1; true }
            _ => false,
        };
        let credit = MoveCredit { reads: move_credit, staging, commit };
        if call_short {
            let frontier = runtime.pool().raw_member_next_records();
            let stats = runtime.pool().stats();
            let version = old_inode.data_version + 1;
            let proposed = [keyspace.content_chunk(inode, version, source.chunk_index),
                            keyspace.content(inode, version)];
            eprintln!("signed-rebake-source: capture floor refusal begin");
            let result = ExactChunkSource::capture(runtime, &before, credit);
            eprintln!("signed-rebake-source: capture floor refusal end");
            assert!(matches!(result, Err(FileSystemError::CorruptState {
                reason: "rebake cannot fund its remaining seals and selection",
            })), "capture must refuse before handing off a source");
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            let after = runtime.pool().stats();
            assert_eq!(stats.total_write_ops, after.total_write_ops);
            assert_eq!(stats.total_read_ops, after.total_read_ops);
            assert!(!runtime.publication_requires_reopen());
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            drop(fs);
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            for key in proposed {
                assert!(fs.pool_runtime().pool().raw_primary_store().location_of(key).is_none());
            }
            return;
        }
        let read_source = ExactChunkSource::capture(runtime, &before, credit).unwrap();
        let budget = runtime.pool().worker_budget().clone();
        let hold_final_read = case == RebakeCase::Select
            && std::env::var_os("TIDEFS_TEST_SIGNED_REBAKE_HOLD_FINAL_READ").is_some();
        let hold = if !hold_final_read && matches!(case, RebakeCase::Select | RebakeCase::SourceReborn) {
            std::env::var_os("TIDEFS_TEST_STALL_EXACT_READ_OFFSET").map(|offset| {
                std::fs::write(offset, source_location.record_offset.to_string()).unwrap();
                let gate = std::fs::OpenOptions::new().read(true).write(true)
                    .open(std::env::var_os("TIDEFS_TEST_STALL_RELEASE").unwrap()).unwrap();
                let held = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_STALL_READY").unwrap());
                assert!(!held.exists());
                std::fs::File::create_new(std::env::var_os("TIDEFS_TEST_STALL_ARM").unwrap()).unwrap();
                (gate, held)
            })
        } else {
            None
        };
        drop(fs);
        let guard_key = ObjectKey::from_name(b"foreground append during signed source copy");
        enum Prepared {
            Copy(PreparedChunkMove),
            Signed(SignedSuccessor),
            Checked(Result<Validated>, Grant),
        }
        fn await_result(lane: &mut PreparationLane<Prepared>) -> PreparationResult<Prepared> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                if let Some(result) = lane.try_collect() { return result; }
                assert!(std::time::Instant::now() < deadline, "worker did not reach terminal result");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        let mut slot = PreparationLane::new().unwrap();
        let source_inode = old_inode.clone();
        let chunk_index = source.chunk_index;
        let (worker_id, source_worker) = std::sync::mpsc::channel();
        assert!(slot.start(|| reserve(&budget), move |cancelled| {
            worker_id.send(std::thread::current().id()).unwrap();
            eprintln!("signed-rebake-source: worker begin");
            let result = read_source.prepare(auth, SourceInode::Mounted(&source_inode, inode_key), chunk_index, cancelled);
            eprintln!("signed-rebake-source: worker end");
            Ok(Prepared::Copy(result?))
        }));
        if let Some((gate, held)) = &hold {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !held.exists() {
                assert!(!slot.is_finished() && std::time::Instant::now() < deadline,
                        "source copy did not enter the exact member read");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(reserve(&budget).is_none());
            if host_slots { assert!(budget.try_reserve(1).is_some()); }
            {
                let mut owner = child.borrow_mut();
                let runtime = owner.pool_runtime_mut("foreground while the source read is held").unwrap();
                assert!(runtime.pool().raw_singleton_read_pins_active());
                eprintln!("signed-rebake-source: foreground begin");
                runtime.pool_mut().put(DeviceIoClass::Data, guard_key, b"source copy guard").unwrap();
                runtime.pool_mut().sync_all().unwrap();
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                assert!(!slot.is_finished());
                eprintln!("signed-rebake-source: foreground end");
            }
            std::io::Write::write_all(&mut &*gate, b"g").unwrap();
        }
        let PreparationResult::Finished(Ok(Prepared::Copy(prepared))) = await_result(&mut slot) else {
            panic!("expected a completed source copy");
        };
        let source_worker = source_worker.try_recv().unwrap();
        assert!(reserve(&budget).is_some());
        let grant = prepared.remaining_reads();
        assert_eq!(move_credit.content.reads - grant.content.reads, 1);
        assert_eq!(move_credit.content.bytes - grant.content.bytes, source_location.payload_len);
        assert_eq!(move_credit.metadata.reads - grant.metadata.reads, 6);
        assert_eq!(grant.final_read, move_credit.final_read);
        let mut fs = child.borrow_mut();
        let runtime = fs.pool_runtime_mut("seal serial rebake fixture").unwrap();
        if case == RebakeCase::SourceReborn {
            // Reissue the exact signed layout bytes, but change the raw birth
            // without changing the selected filesystem root or source chunk.
            let key = keyspace.content(inode, old_inode.data_version);
            let birth = runtime.pool().raw_receipt_identity(DeviceIoClass::Data, key).unwrap();
            let (bytes, _) = runtime.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
            runtime.pool_mut().put_with_receipt(DeviceIoClass::Data, key, &bytes).unwrap();
            runtime.pool_mut().sync_all().unwrap();
            assert_ne!(runtime.pool().raw_receipt_identity(DeviceIoClass::Data, key), Some(birth));
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            let frontier = runtime.pool().raw_member_next_records();
            let before = runtime.pool().stats();
            eprintln!("signed-rebake-source: birth refusal begin");
            assert!(matches!(prepared.seal(runtime), Err(FileSystemError::CorruptState {
                reason: "rebake source records changed before seal",
            })));
            eprintln!("signed-rebake-source: birth refusal end");
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            assert_eq!(runtime.pool().stats().total_read_ops, before.total_read_ops);
            assert_eq!(runtime.pool().stats().total_write_ops, before.total_write_ops);
            drop(fs);
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            if hold.is_some() {
                assert_eq!(fs.pool_runtime().pool().get(DeviceIoClass::Data, guard_key).unwrap().as_deref(), Some(&b"source copy guard"[..]));
            }
            return;
        }
        if case == RebakeCase::CanonicalDamage {
            use tidefs_local_object_store::pool::Pool;
            let root_key = Pool::canonical_root_key();
            let location = runtime.pool().raw_primary_store().location_of(root_key).unwrap();
            let position = location.payload_offset;
            let member = std::fs::OpenOptions::new().read(true).write(true).open(&devices[0]).unwrap();
            let mut saved = [0];
            member.read_exact_at(&mut saved, position).unwrap();
            member.write_all_at(&[saved[0] ^ 1], position).unwrap();
            member.sync_data().unwrap();
            let frontier = runtime.pool().raw_member_next_records();
            let writes = runtime.pool().stats().total_write_ops;
            // Neither the Store's local identity nor the signed source pairs
            // have changed. The stage must still read the selected member.
            assert_eq!(runtime.filesystem_replacement_source(&before), Some(old_reference));
            eprintln!("signed-rebake-source: canonical refusal begin");
            let result = prepared.seal(runtime);
            eprintln!("signed-rebake-source: canonical refusal end");
            member.write_all_at(&saved, position).unwrap();
            member.sync_data().unwrap();
            assert!(matches!(result, Err(FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::Store(_)))));
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            assert_eq!(runtime.pool().stats().total_write_ops, writes);
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            drop(fs);
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            return;
        }
        if case == RebakeCase::DependencyBarrier {
            eprintln!("signed-rebake-source: failed batch begin");
            let result = prepared.seal(runtime);
            eprintln!("signed-rebake-source: failed batch end");
            let Err(FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::Store(StoreError::Io { source: error, .. }))) = result else {
                panic!("the batch must report the member I/O error");
            };
            assert_eq!(error.raw_os_error(), Some(5));
            assert!(runtime.publication_requires_reopen());
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            let new_version = old_inode.data_version + 1;
            let leaf = keyspace.content_chunk(inode, new_version, source.chunk_index);
            let parent = keyspace.content(inode, new_version);
            let frontier = runtime.pool().raw_member_next_records();
            assert!(matches!(runtime.stage_filesystem_replacement_with_parent(&before, (leaf, b""), parent, &mut { staging_grant }, |_| {
                panic!("fenced retry encoded a parent")
            }), Err(tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen)));
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            drop(fs);
            // Do not clean-close or sync the quarantined owner.
            drop(child);
            drop(primary);
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            return;
        }
        eprintln!("signed-rebake-source: stage begin");
        let started = std::time::Instant::now();
        let moved_chunk = prepared.seal(runtime).unwrap();
        let seal_ns = started.elapsed().as_nanos();
        eprintln!("signed-rebake-seal: dependencies ns={seal_ns}");
        let new_inode = moved_chunk.inode().clone();
        let (old_key, old_receipt) = (moved_chunk.old_key, moved_chunk.old_receipt.clone());
        let (new_key, new_receipt) = (moved_chunk.new_key, moved_chunk.new_receipt.clone());
        eprintln!("signed-rebake-source: stage end");
        assert_eq!(old_key, source_key);
        assert_ne!(new_receipt.generation, old_receipt.generation);
        assert_eq!(new_receipt.policy, old_receipt.policy);
        assert_eq!(new_receipt.epoch, old_receipt.epoch);
        let ContentLayout::Chunked(next_layout) = MountedContentReadAuthority::for_dataset(runtime.pool(), id)
            .read_layout(inode, &new_inode).unwrap()
        else {
            panic!("staged layout must remain chunked");
        };
        let mut exact_layout = layout.clone();
        let moved = exact_layout.chunks.iter_mut().find(|row| row.chunk_index == source.chunk_index).unwrap();
        moved.data_version = new_inode.data_version;
        moved.placement_receipt_generation = new_receipt.generation;
        moved.checksum = next_layout.chunks.iter().find(|row| row.chunk_index == source.chunk_index).unwrap().checksum;
        exact_layout.data_version = new_inode.data_version;
        assert_eq!(next_layout, exact_layout);
        let mut exact_inode = old_inode.clone();
        exact_inode.data_version += 1;
        assert_eq!(new_inode, exact_inode);

        let tx = moved_chunk.first_transaction().unwrap();
        let occupied = keyspace.transaction_superblock(tx);
        let earlier = b"earlier interrupted filesystem transaction".to_vec();
        runtime.pool_mut().put_prepublication_metadata_batch(&[(occupied, earlier.clone())]).unwrap();
        let before_refusal = runtime.pool().raw_member_next_records();
        assert!(matches!(moved_chunk.encode_successor(tx + 1),
            Err(FileSystemError::CorruptState { reason: "rebake successor does not advance the exact transaction slot" })));
        let (collided_root, collided) = moved_chunk.encode_successor(tx).unwrap();
        let collided: Vec<_> = collided.iter().map(|(key, bytes)| (*key, bytes.as_slice())).collect();
        let mut diagnostic_staging = staging_grant;
        assert!(matches!(runtime.stage_filesystem_replacement_root(
            &before, collided_root.generation, &encode_root_commit(&collided_root), &collided, &mut diagnostic_staging,
        ), Err(tidefs_pool_runtime::PoolRuntimeError::Store(StoreError::ImmutableKeyOccupied { key })) if key == occupied));
        assert_eq!(runtime.pool().raw_member_next_records(), before_refusal);
        assert_eq!(runtime.dataset_root(id), Some(&old_reference));
        assert_eq!(get_pool_transaction_metadata(runtime.pool(), occupied).unwrap(), Some(earlier));

        // The fixture explicitly supplies another identity, not an inline
        // search in the signer. Publication still verifies exact vacancy.
        let tx = tx.checked_add(FILESYSTEM_ROOT_SLOT_COUNT).unwrap();
        let sign_guard = ObjectKey::from_name(b"foreground append during successor signing");
        let hold_signer = matches!(case, RebakeCase::Select | RebakeCase::StagedLayoutReborn);
        let (entered, active) = std::sync::mpsc::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let demand = std::sync::atomic::AtomicBool::new(false);
        let before_sign = runtime.pool().stats();
        drop(fs);
        assert!(slot.start(|| reserve(&budget), move |cancelled| {
            assert_eq!(std::thread::current().id(), source_worker);
            eprintln!("signed-rebake-signer: begin");
            if hold_signer {
                entered.send(()).unwrap();
                proceed.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            }
            if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                return Err(FileSystemError::CorruptState { reason: "rebake signing cancelled" });
            }
            let result = moved_chunk.sign(tx);
            eprintln!("signed-rebake-signer: end");
            Ok(Prepared::Signed(result?))
        }));
        let after_foreground = if hold_signer {
            active.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            assert!(reserve(&budget).is_none());
            let mut owner = child.try_borrow_mut().expect("the signer may not hold the owner");
            let runtime = owner.pool_runtime_mut("foreground while the successor signer is held").unwrap();
            assert_eq!(runtime.pool().raw_member_next_records(), before_refusal);
            eprintln!("signed-rebake-signer: foreground begin");
            if case == RebakeCase::StagedLayoutReborn {
                let key = keyspace.content(inode, new_inode.data_version);
                let (payload, old) = runtime.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
                let (_, new) = runtime.pool_mut().put_with_receipt(DeviceIoClass::Data, key, &payload).unwrap();
                assert_ne!(old.generation, new.generation);
            } else {
                runtime.pool_mut().put(DeviceIoClass::Data, sign_guard, b"signing guard").unwrap();
            }
            runtime.pool_mut().sync_all().unwrap();
            eprintln!("signed-rebake-signer: foreground end");
            assert_eq!(runtime.filesystem_replacement_source(&before), Some(old_reference));
            assert_ne!(runtime.pool().raw_member_next_records(), before_refusal);
            assert!(!slot.is_finished());
            let stats = runtime.pool().stats();
            drop(owner);
            release.send(()).unwrap();
            stats
        } else {
            before_sign
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let signed = loop {
            match slot.try_collect_for_owner(&child, &demand) {
                Some(PreparationResult::Finished(Ok(Prepared::Signed(signed)))) => break signed,
                Some(_) => panic!("expected a completed successor signature"),
                None => {
                    assert!(std::time::Instant::now() < deadline, "signer did not finish");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        };
        let (bytes, pending) = signed.encoded();
        let next = decode_root_commit(bytes).unwrap();
        assert_eq!(next.transaction_id, tx);
        let metadata: Vec<_> = pending.iter().map(|(key, value)| (*key, value.as_slice())).collect();
        let metadata_keys: Vec<_> = pending.iter().map(|(key, _)| *key).collect();
        let mut fs = child.borrow_mut();
        let runtime = fs.pool_runtime_mut("seal signed successor on the original owner").unwrap();
        assert_eq!(runtime.pool().stats().total_read_ops, after_foreground.total_read_ops);
        assert_eq!(runtime.pool().stats().total_write_ops, after_foreground.total_write_ops);
        if !hold_signer {
            assert_eq!(runtime.pool().raw_member_next_records(), before_refusal);
        }
        assert!(!metadata.is_empty());
        assert!(!metadata.iter().any(|(key, _)| *key == inherited_directory || *key == inherited_chunk));
        let frontier = runtime.pool().raw_member_next_records();
        let mut writer = runtime.payload_claim();
        let credit = runtime.physical_capacity().unwrap().available_bytes;
        writer.replace(runtime, credit, credit).unwrap();
        assert!(matches!(
            runtime.stage_filesystem_replacement_root(&before, next.generation, bytes, &metadata, &mut diagnostic_staging),
            Err(tidefs_pool_runtime::PoolRuntimeError::Store(
                StoreError::NoSpace
            ))
        ));
        assert_eq!(writer.reserved_bytes(), credit);
        assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        for (key, _) in &metadata {
            assert!(get_pool_transaction_metadata(runtime.pool(), *key)
                .unwrap()
                .is_none());
        }
        drop(writer);
        let excess_count = vec![metadata[0]; Pool::MAX_REPLACEMENT_STAGING_OBJECTS];
        let excess_bytes = vec![0; Pool::MAX_REPLACEMENT_STAGING_PAYLOAD_BYTES];
        for oversized in [excess_count.as_slice(), &[(metadata[0].0, &excess_bytes)]] {
            assert!(matches!(
                runtime.stage_filesystem_replacement_root(
                    &before,
                    next.generation,
                    bytes,
                    oversized,
                    &mut diagnostic_staging,
                ),
                Err(tidefs_pool_runtime::PoolRuntimeError::InvalidFilesystem(
                    "replacement transaction metadata does not fit one batch"
                ))
            ));
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
        }
        let refusal = match case {
            RebakeCase::StagedLayoutReborn => Some("rebake records changed before successor seal"),
            _ => None,
        };
        let before_stage = runtime.pool().stats();
        if case == RebakeCase::StagedLayoutReborn {
            eprintln!("signed-rebake-signer: birth refusal begin");
        }
        if refusal.is_none() {
            eprintln!("signed-rebake-seal: successor begin");
        }
        let started = std::time::Instant::now();
        let stage = signed.stage(runtime);
        let seal_ns = started.elapsed().as_nanos();
        if refusal.is_none() {
            eprintln!("signed-rebake-seal: successor ns={seal_ns}");
        }
        if let Some(reason) = refusal {
            eprintln!("signed-rebake-signer: birth refusal end");
            assert_eq!(runtime.pool().stats().total_read_ops, before_stage.total_read_ops);
            assert_eq!(runtime.pool().stats().total_write_ops, before_stage.total_write_ops);
            assert!(matches!(stage, Err(FileSystemError::CorruptState { reason: actual }) if actual == reason));
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            assert!(!runtime.publication_requires_reopen());
            for key in metadata_keys {
                assert!(runtime.pool().raw_primary_store().location_of(key).is_none());
            }
            slot.close();
            drop(fs);
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            assert_eq!(fs.pool_runtime().pool().placement_receipt_for_key(DeviceIoClass::Data, new_key).unwrap(), Some(new_receipt));
            return;
        }
        let staged_move = stage.unwrap();
        let ready = Arc::clone(staged_move.staged());
        let staged = ready.reference();
        assert_eq!(runtime.dataset_root(id), Some(&old_reference));
        assert_eq!(fs.stat("/data").unwrap(), old_inode);
        drop(fs);
        child.publish_open_read(inode, 9, 1);
        let old_read = {
            let views = child.open_file_reads.lock().unwrap();
            let view = views
                .iter()
                .flatten()
                .next()
                .expect("attached detached view");
            assert_eq!(view.read.file, (&old_inode).into());
            // Admit under the same lock as read_open_range, but defer the
            // receipt and payload lookups until after root selection.
            (
                view.read.source.pin().expect("pin old raw generation"),
                view.read.file,
            )
        };
        let has_view = || {
            child
                .open_file_reads
                .lock()
                .unwrap()
                .iter()
                .any(Option::is_some)
        };
        assert!(has_view());
        let (validation, budget, inherited, validation_cost) = child
            .scoped_file_change(false, |owner| {
                assert!(!has_view(), "withdraw before publishing the root");
                assert_eq!(owner.mounted_mutation_quiescence_failure(), None);
                let runtime = owner.pool_runtime_mut("select serial rebake fixture")?;
                let current = &before;
                let foreign = runtime.capture_filesystem_root_replacement(id)?;
                let frontiers = runtime.pool().raw_member_next_records();
                let location = runtime
                    .pool()
                    .raw_primary_store()
                    .location_of(staged.object_key)
                    .unwrap();
                let member = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&devices[0])
                    .unwrap();
                let mut byte = [0];
                member.read_exact_at(&mut byte, location.payload_offset).unwrap();
                member
                    .write_all_at(&[byte[0] ^ 1], location.payload_offset)
                    .unwrap();
                member.sync_data().unwrap();

                // A different attempt cannot spend this stage's credit,
                // even if its staged payload was damaged after staging.
                let exact = runtime.quote_filesystem_replacement_read(current, &ready).expect("staged root read bound");
                assert_eq!(exact.reads, 3, "small receipt/body/receipt frames");
                let mut reserve = exact;
                assert_eq!(runtime.publish_filesystem_root_replacement(&foreign, &ready, &mut reserve)?,
                    FilesystemReplacementOutcome::WrongOwnerOrAttempt);
                assert_eq!(reserve, exact);
                assert!(matches!(
                    runtime.publish_filesystem_root_replacement(current, &ready, &mut reserve),
                    Err(tidefs_pool_runtime::PoolRuntimeError::Store(_)),
                ));
                assert_eq!(runtime.pool().raw_member_next_records(), frontiers);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                assert!(!runtime.publication_requires_reopen());

                member.write_all_at(&byte, location.payload_offset).unwrap();
                member.sync_data().unwrap();
                assert_eq!(reserve, Default::default());
                let funded = Grant {
                    metadata: ReplacementReadCredit { reads: 32, bytes: 2 << 20 },
                    content: ReplacementReadCredit { reads: 32, bytes: 2 << 20 },
                    control: ReplacementReadCredit { reads: 192, bytes: 1 << 20 },
                    final_read: exact,
                };
                let mut remaining = funded;
                let mut validated = Validated::read_for_diagnosis(runtime, current, &ready, auth, &mut remaining, funded_commit)?;
                assert_eq!(validated.state.inodes.get(&inode), Some(&new_inode));
                let spent = |before: ReplacementReadCredit, after: ReplacementReadCredit| ReplacementReadCredit {
                    reads: before.reads - after.reads, bytes: before.bytes - after.bytes,
                };
                let exact_grant = Grant {
                    metadata: spent(funded.metadata, remaining.metadata),
                    content: spent(funded.content, remaining.content),
                    control: spent(funded.control, remaining.control),
                    final_read: exact,
                };
                let mut short = exact_grant;
                short.content.bytes -= 1;
                assert!(matches!(Validated::read_for_diagnosis(runtime, current, &ready, auth, &mut short, funded_commit),
                    Err(FileSystemError::CorruptState { reason: "dependency unavailable within rebake grant" })));

                // Damage a dependency outside staging. Its birth is still
                // current, but the charged verifier must fail on the bytes.
                let inherited = runtime.pool().raw_primary_store().location_of(inherited_chunk).unwrap();
                let mut old = [0];
                member.read_exact_at(&mut old, inherited.payload_offset).unwrap();
                member.write_all_at(&[old[0] ^ 1], inherited.payload_offset).unwrap();
                member.sync_data().unwrap();
                let damaged = Validated::read_for_diagnosis(runtime, current, &ready, auth, &mut { exact_grant }, funded_commit);
                assert!(matches!(damaged, Err(FileSystemError::Store(_))));
                member.write_all_at(&old, inherited.payload_offset).unwrap();
                member.sync_data().unwrap();
                assert_eq!(runtime.pool().raw_member_next_records(), frontiers);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));

                // A new physical birth for identical inherited metadata
                // invalidates the completed check, not the signed manifest.
                let (directory, old_receipt) = runtime.pool().get_with_current_receipt(
                    DeviceIoClass::Metadata, inherited_directory,
                )?.unwrap();
                let (_, new_receipt) = runtime.pool_mut().put_with_receipt(
                    DeviceIoClass::Metadata, inherited_directory, &directory,
                )?;
                assert_ne!(old_receipt.generation, new_receipt.generation);
                let frontier = runtime.pool().raw_member_next_records();
                let read_ops = runtime.pool().stats().total_read_ops;
                assert_eq!(validated.select(runtime)?, FilesystemReplacementOutcome::EvidenceChanged);
                assert_eq!(validated.remaining_commit(), funded_commit);
                assert_eq!(runtime.pool().stats().total_read_ops, read_ops);
                assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                assert!(!runtime.publication_requires_reopen());

                // This carrier supplies an already quiet Pool. The funded
                // selection must never drain the preceding foreground write.
                runtime.pool_mut().sync_all()?;
                let frontier = runtime.pool().raw_member_next_records();
                let mut remaining = exact_grant;
                let mut validated = Validated::read_for_diagnosis(runtime, current, &ready, auth, &mut remaining, funded_commit)?;
                for left in [remaining.metadata, remaining.content, remaining.control, remaining.final_read] {
                    assert_eq!(left, ReplacementReadCredit::default());
                }
                let mut short_read = ReplacementReadCredit { bytes: exact.bytes - 1, ..exact };
                let short_commit = ReplacementCommitCredit { data_barriers: 1, ..funded_commit };
                let mut short = Validated::read_for_diagnosis(runtime, current, &ready, auth, &mut { exact_grant }, short_commit)?;
                let mut commit = funded_commit;
                let stats = runtime.pool().stats();
                eprintln!("signed-funded-rebake: refusals begin");
                assert_eq!(runtime.publish_filesystem_root_replacement_with_credit(
                    current, &ready, &mut short_read, &mut commit,
                )?, FilesystemReplacementOutcome::FinalReadNotFunded);
                assert_eq!(short_read, ReplacementReadCredit { bytes: exact.bytes - 1, ..exact });
                assert_eq!(commit, funded_commit);
                assert_eq!(short.select(runtime)?, FilesystemReplacementOutcome::CommitNotFunded);
                eprintln!("signed-funded-rebake: refusals end");
                assert_eq!(short.remaining_commit(), short_commit);
                assert_eq!(runtime.pool().stats().total_read_ops, stats.total_read_ops);
                assert_eq!(runtime.pool().stats().total_write_ops, stats.total_write_ops);
                assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                member.write_all_at(&[byte[0] ^ 1], location.payload_offset).unwrap();
                member.sync_data().unwrap();
                eprintln!("signed-funded-rebake: damaged read begin");
                assert!(matches!(
                    validated.select(runtime),
                    Err(FileSystemError::PoolRuntime(tidefs_pool_runtime::PoolRuntimeError::Store(_))),
                ));
                eprintln!("signed-funded-rebake: damaged read end");
                assert_eq!(validated.remaining_commit().data_barriers, 0, "read failure cannot refund commit credit");
                let after = runtime.pool().stats();
                assert!(matches!(validated.select(runtime), Err(FileSystemError::CorruptState {
                    reason: "rebake selection already attempted",
                })));
                assert_eq!(runtime.pool().stats().total_read_ops, after.total_read_ops);
                assert_eq!(runtime.pool().stats().total_write_ops, after.total_write_ops);
                assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                assert!(!runtime.publication_requires_reopen());
                member.write_all_at(&byte, location.payload_offset).unwrap();
                member.sync_data().unwrap();
                let budget = runtime.pool().worker_budget().clone();
                Ok((staged_move.prepare_validation(runtime)?, budget, (inherited, old), exact_grant))
            })
            .unwrap();
        // The opt-in Linux runner holds the worker just before the positioned
        // read of this exact staged root. No production read hook is needed.
        let member_hold = (case == RebakeCase::Cancel)
            .then(|| std::env::var_os("TIDEFS_TEST_STALL_EXACT_READ_OFFSET"))
            .flatten().map(|offset| {
            let owner = child.borrow_mut();
            let pool = owner.pool_runtime().pool();
            let location = pool.raw_primary_store().location_of(ready.reference().object_key).unwrap();
            std::fs::write(offset, location.record_offset.to_string()).unwrap();
            let gate = std::fs::OpenOptions::new().read(true).write(true)
                .open(std::env::var_os("TIDEFS_TEST_STALL_RELEASE").unwrap()).unwrap();
            let held = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_STALL_READY").unwrap());
            assert!(!held.exists());
            std::fs::File::create_new(std::env::var_os("TIDEFS_TEST_STALL_ARM").unwrap()).unwrap();
            let probe = std::sync::Arc::new(pool.detached_member_source().unwrap().unwrap());
            // The retained open-file view already holds one of the two pins.
            assert!(probe.pin().is_some());
            (gate, held, pool.stats(), probe)
        });
        let foreground_key = ObjectKey::from_name(b"foreground append during signed-only validation");
        let validation_start = validation.remaining_reads();
        let final_read = validation.final_read();
        let short_start = (case == RebakeCase::ValidationReadShort).then(|| {
            let owner = child.borrow();
            let pool = owner.pool_runtime().pool();
            (pool.raw_member_next_records(), pool.stats().total_write_ops)
        });
        let checked = {
            let (started, active) = std::sync::mpsc::channel();
            let (release, proceed) = std::sync::mpsc::channel();
            let busy = budget.try_reserve(budget.limit(2)).expect("shared worker budget is idle");
            assert!(!slot.start(|| reserve(&budget), |_| panic!("no optional fallback")));
            drop(busy);
            assert!(slot.start(|| reserve(&budget), move |cancelled| {
                assert_eq!(std::thread::current().id(), source_worker);
                eprintln!("off-owner-rebake: validation begin");
                let (checked, remaining) = validation.run(cancelled, move || {
                    eprintln!("off-owner-rebake: first pair checked");
                    started.send(()).unwrap();
                    proceed.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
                });
                eprintln!("off-owner-rebake: validation end");
                Ok(Prepared::Checked(checked, remaining))
            }));
            if let Some((_, held, _, probe)) = &member_hold {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !held.exists() {
                    assert!(!slot.is_finished() && std::time::Instant::now() < deadline,
                            "validation did not enter the exact member read");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(probe.pin().is_none());
            } else {
                active.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            }
            assert!(reserve(&budget).is_none());
            assert!(!slot.start(|| reserve(&budget), |_| panic!("cannot replace a live ticket")));
            if case == RebakeCase::Cancel {
                eprintln!("supervised-rebake: cancel");
                slot.cancel();
                assert!(reserve(&budget).is_none());
                if let Some((gate, _, _, probe)) = &member_hold {
                    assert!(!slot.is_finished());
                    assert!(slot.try_collect().is_none());
                    assert!(probe.pin().is_none());
                    eprintln!("supervised-rebake: cancellation kept the live member pin");
                    std::io::Write::write_all(&mut &*gate, b"g").unwrap();
                    active.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
                }
            } else if case == RebakeCase::ForegroundFsync {
                let mut owner = primary.borrow_mut();
                let generation = owner.pool_runtime().generation();
                eprintln!("off-owner-rebake: foreground begin");
                foreground_guard[..16].copy_from_slice(b"foreground guard");
                owner.write_file("/guard", 0, &foreground_guard[..16]).unwrap();
                owner.fsync_file("/guard").unwrap();
                eprintln!("off-owner-rebake: foreground end");
                assert!(owner.pool_runtime().generation() > generation);
                assert_ne!(owner.pool_runtime().dataset_root(ROOT_DATASET_ID), Some(&sibling_root));
                assert_eq!(owner.pool_runtime().dataset_root(id), Some(&old_reference));
            } else if case != RebakeCase::ValidationReadShort {
                let mut owner = child.borrow_mut();
                let runtime = owner.pool_runtime_mut("foreground while validation is posted").unwrap();
                let before = runtime.pool().raw_member_next_records();
                eprintln!("off-owner-rebake: foreground begin");
                runtime.pool_mut().put(DeviceIoClass::Data, foreground_key, b"foreground guard").unwrap();
                runtime.pool_mut().sync_all().unwrap();
                eprintln!("off-owner-rebake: foreground end");
                assert_ne!(runtime.pool().raw_member_next_records(), before);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            }
            release.send(()).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !slot.is_finished() {
                assert!(std::time::Instant::now() < deadline, "worker did not reach terminal result");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            eprintln!("supervised-rebake: terminal uncollected");
            if let Some((_, _, before, probe)) = &member_hold {
                let owner = child.borrow_mut();
                let pool = owner.pool_runtime().pool();
                let after = pool.stats();
                assert!(probe.pin().is_some());
                assert_eq!(after.total_read_ops - before.total_read_ops, 3);
                assert_eq!(after.total_write_ops, before.total_write_ops);
            }
            assert!(reserve(&budget).is_none());
            assert!(!slot.start(|| reserve(&budget), |_| panic!("cannot replace an uncollected result")));
            {
                let foreground = child.borrow();
                let before = foreground.pool_runtime().pool().stats();
                eprintln!("supervised-rebake: owner contention begin");
                assert!(slot.try_collect_for_owner(&child, &demand).is_none());
                assert!(reserve(&budget).is_none());
                assert!(!slot.start(|| reserve(&budget), |_| panic!("the ready result still owns the slot")));
                eprintln!("supervised-rebake: owner contention end");
                let after = foreground.pool_runtime().pool().stats();
                assert_eq!(after.total_read_ops, before.total_read_ops);
                assert_eq!(after.total_write_ops, before.total_write_ops);
            }
            demand.store(case == RebakeCase::DemandAtCollection, std::sync::atomic::Ordering::Release);
            let checked = match slot.try_collect_for_owner(&child, &demand).expect("terminal result") {
                PreparationResult::Cancelled => None,
                PreparationResult::Finished(Ok(Prepared::Checked(result, grant))) => Some((result, grant)),
                _ => panic!("expected terminal signed validation"),
            };
            assert!(reserve(&budget).is_some());
            eprintln!("supervised-rebake: collected");
            slot.close();
            assert!(!slot.start(|| reserve(&budget), |_| panic!("closed worker")));
            checked
        };
        if let Some(sibling) = foreground_inode {
            let (result, _) = checked.expect("live worker result");
            let mut validated = result.unwrap();
            child.publish_open_read(inode, 9, 1);
            primary.publish_open_read(sibling, 10, 1);
            let view_count = || child.open_file_reads.lock().unwrap().iter().flatten().count();
            assert_eq!(view_count(), 2);
            let (stats, frontier) = {
                let owner = child.borrow();
                let runtime = owner.pool_runtime();
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                assert!(runtime.filesystem_replacement_source(&before).is_none());
                (runtime.pool().stats(), runtime.pool().raw_member_next_records())
            };
            assert_eq!(validated.remaining_final_read(), final_read);
            let (outcome, displaced) = try_select_and_install_file(
                &child, &mut validated, old_reference, inode, &demand,
            ).unwrap().expect("terminal stale refusal");
            assert_eq!(outcome, FilesystemReplacementOutcome::StaleCapture);
            assert!(displaced.is_none());
            assert_eq!(validated.remaining_commit(), funded_commit);
            assert_eq!(validated.remaining_final_read(), final_read);
            assert_eq!(view_count(), 2, "stale Pool capture must not withdraw open views");
            {
                let owner = child.borrow();
                let runtime = owner.pool_runtime();
                assert_eq!(runtime.pool().stats().total_read_ops, stats.total_read_ops);
                assert_eq!(runtime.pool().stats().total_write_ops, stats.total_write_ops);
                assert_eq!(runtime.pool().raw_member_next_records(), frontier);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                assert!(!runtime.publication_requires_reopen());
            }
            assert_eq!(child.read_open_range(inode, 9, 1, offset, len).unwrap().unwrap(), read_expected);
            assert_eq!(primary.read_open_range(sibling, 10, 1, 0, len).unwrap().unwrap(), foreground_guard);
            drop(old_read);
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            drop(fs);
            assert_eq!(open(RecoveryPolicy::ReadOnly).read_file("/guard").unwrap(), foreground_guard);
            eprintln!("signed rebake: stale Pool capture preserved both detached views");
            return;
        }
        if matches!(case, RebakeCase::Cancel | RebakeCase::ValidationReadShort | RebakeCase::DemandAtCollection) {
            let mut owner = child.borrow_mut();
            let runtime = owner.pool_runtime_mut("refuse completed optional validation").unwrap();
            let before = runtime.pool().stats();
            let frontier = runtime.pool().raw_member_next_records();
            eprintln!("supervised-rebake: refusal begin");
            if let Some((before_validation, writes)) = short_start {
                let (result, left) = checked.expect("terminal short validation");
                assert!(matches!(result, Err(FileSystemError::CorruptState {
                    reason: "rebake read grant cannot cover signed rows",
                })));
                assert_eq!(validation_start.content.reads + 1, validation_cost.content.reads);
                assert_eq!(left.content, validation_start.content);
                // Only the typed root, superblock, and inline manifest were read.
                assert_eq!(validation_start.metadata.reads - left.metadata.reads, 3);
                assert_eq!(validation_start.control.reads - left.control.reads, 6);
                assert_eq!(left.final_read, validation_start.final_read);
                assert_eq!(frontier, before_validation);
                assert_eq!(before.total_write_ops, writes);
            } else {
                assert!(checked.is_none(), "cancelled or demand-preempted work must not return evidence");
            }
            eprintln!("supervised-rebake: refusal end");
            assert_eq!(runtime.pool().stats().total_read_ops, before.total_read_ops);
            assert_eq!(runtime.pool().stats().total_write_ops, before.total_write_ops);
            assert_eq!(runtime.pool().raw_member_next_records(), frontier);
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            assert!(!runtime.publication_requires_reopen());
            drop(owner);
            drop(old_read);
            if matches!(case, RebakeCase::Cancel | RebakeCase::DemandAtCollection) {
                primary.borrow_mut().rollback_transaction().unwrap();
            }
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            return;
        }
        let (result, left) = checked.expect("live worker result");
        let mut validated = result.unwrap();
        for (start, remaining, observed) in [
            (validation_start.metadata, left.metadata, validation_cost.metadata),
            (validation_start.content, left.content, validation_cost.content),
            (validation_start.control, left.control, validation_cost.control),
        ] {
            assert_eq!(start.reads - remaining.reads, observed.reads);
            assert_eq!(start.bytes - remaining.bytes, observed.bytes);
        }
        assert_eq!(left.content.reads, 0);
        assert_eq!(left.final_read, validation_start.final_read);
        assert_eq!(move_credit.final_read.reads - left.final_read.reads, final_read.reads);
        assert_eq!(move_credit.final_read.bytes - left.final_read.bytes, final_read.bytes);
        let (inherited, old) = inherited;
        if case == RebakeCase::ValidatedBirthReborn {
            let mut owner = child.borrow_mut();
            let runtime = owner.pool_runtime_mut("replace a validated receipt birth").unwrap();
            let pool = runtime.pool_mut();
            let (bytes, old_receipt) = pool.get_with_current_receipt(
                DeviceIoClass::Metadata, inherited_directory,
            ).unwrap().unwrap();
            let (_, new_receipt) = pool.put_with_receipt(
                DeviceIoClass::Metadata, inherited_directory, &bytes,
            ).unwrap();
            assert_ne!(old_receipt.generation, new_receipt.generation);
            pool.sync_all().unwrap();
        }
        // The foreground guard append uses the broad mutating borrow, so
        // publish an exact old view again before testing scoped withdrawal.
        child.publish_open_read(inode, 9, 1);
        assert!(has_view());
        if case == RebakeCase::ValidatedBirthReborn {
            let sibling = primary.borrow().stat("/selector-guard").unwrap().inode_id;
            primary.publish_open_read(sibling, 10, 1);
            let view_count = || child.open_file_reads.lock().unwrap().iter().flatten().count();
            assert_eq!(view_count(), 2);
            let (stats, frontier) = {
                let owner = child.borrow();
                let pool = owner.pool_runtime().pool();
                (pool.stats(), pool.raw_member_next_records())
            };
            let commit = validated.remaining_commit();
            let read = validated.remaining_final_read();
            let (outcome, displaced) = try_select_and_install_file(
                &child, &mut validated, old_reference, inode, &demand,
            ).unwrap().unwrap();
            assert_eq!(outcome, FilesystemReplacementOutcome::EvidenceChanged);
            assert!(displaced.is_none());
            assert_eq!(validated.remaining_commit(), commit);
            assert_eq!(validated.remaining_final_read(), read);
            assert_eq!(view_count(), 2);
            {
                let owner = child.borrow();
                let runtime = owner.pool_runtime();
                let pool = runtime.pool();
                assert_eq!(pool.stats().total_read_ops, stats.total_read_ops);
                assert_eq!(pool.stats().total_write_ops, stats.total_write_ops);
                assert_eq!(pool.raw_member_next_records(), frontier);
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
                assert!(!runtime.publication_requires_reopen());
            }
            assert_eq!(primary.read_open_range(sibling, 10, 1, 0, len).unwrap().unwrap(),
                       selector_guard);
            drop(old_read);
            primary.borrow_mut().rollback_transaction().unwrap();
            primary.detach_filesystem(child).unwrap();
            primary.into_inner().close_mounted().unwrap();
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&old_reference));
            assert_eq!(fs.stat("/data").unwrap(), old_inode);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            return;
        }
        let (governor, partition) = child.read_cache_budget();
        let inode_bytes = |partition| governor.partition_pressure_state(
            partition, tidefs_cache_core::BudgetCategory::InodeState,
        ).used;
        let baseline = inode_bytes(partition);
        let sibling_partition = primary.read_cache_budget().1;
        let sibling_inode = (case == RebakeCase::Select)
            .then(|| primary.borrow().stat("/selector-guard").unwrap().inode_id);
        let sibling_credit = inode_bytes(sibling_partition);
        let shared_inodes = {
            let owner = child.borrow();
            let mut cache = owner.filesystem.inode_cache.borrow_mut();
            cache.insert(inode, crate::inode_cache::CachedInode { inode: old_inode.clone(), directory: None });
            assert_eq!(cache.get(inode).map(|entry| &entry.inode), Some(&old_inode));
            Arc::clone(&owner.filesystem.state.inodes)
        };
        let charged = inode_bytes(partition);
        // The inode may already be resident. Its exact weight is the change
        // in local resident bytes when the successful install unlinks it.
        let resident_before = child.borrow().filesystem.inode_cache.borrow().report().resident_bytes;
        assert!(charged >= baseline && charged > 0);

        let before = child.borrow().pool_runtime().pool().stats();
        let commit_before = validated.remaining_commit();
        let final_before = validated.remaining_final_read();
        eprintln!("signed-rebake-install: shared map refusal begin");
        let refusal = try_select_and_install_file(&child, &mut validated, old_reference, inode, &demand);
        assert!(matches!(refusal, Err(FileSystemError::CorruptState { reason: "rebake inode map is shared" })));
        eprintln!("signed-rebake-install: shared map refusal end");
        {
            let owner = child.borrow();
            let runtime = owner.pool_runtime();
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            assert_eq!(runtime.pool().stats().total_read_ops, before.total_read_ops);
            assert_eq!(runtime.pool().stats().total_write_ops, before.total_write_ops);
        }
        assert!(has_view());
        assert_eq!(validated.remaining_commit(), commit_before);
        assert_eq!(validated.remaining_final_read(), final_before);
        drop(shared_inodes);

        eprintln!("signed-rebake-install: contention begin");
        {
            let foreground = child.borrow();
            assert!(try_select_and_install_file(&child, &mut validated, old_reference, inode, &demand).unwrap().is_none());
            let tracker = Arc::clone(&foreground.filesystem.writeback_range_tracker);
            let orphans = Arc::clone(&foreground.filesystem.orphan_index);
            drop(foreground);
            let tracker = tracker.lock().unwrap();
            assert!(matches!(try_select_and_install_file(&child, &mut validated, old_reference, inode, &demand),
                Err(FileSystemError::CorruptState { reason: "rebake live predecessor unavailable" })));
            drop(tracker);
            let orphans = orphans.lock().unwrap();
            assert!(matches!(try_select_and_install_file(&child, &mut validated, old_reference, inode, &demand),
                Err(FileSystemError::CorruptState { reason: "rebake live predecessor unavailable" })));
            drop(orphans);
        }
        {
            let views = child.open_file_reads.lock().unwrap();
            assert!(try_select_and_install_file(&child, &mut validated, old_reference, inode, &demand).unwrap().is_none());
            assert!(views.iter().any(Option::is_some));
        }
        eprintln!("signed-rebake-install: contention end");
        {
            let owner = child.borrow();
            let runtime = owner.pool_runtime();
            assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            assert_eq!(runtime.pool().stats().total_read_ops, before.total_read_ops);
            assert_eq!(runtime.pool().stats().total_write_ops, before.total_write_ops);
        }
        assert_eq!(validated.remaining_commit(), commit_before);
        assert_eq!(validated.remaining_final_read(), final_before);

        {
            let owner = child.borrow();
            let mut cache = owner.filesystem.inode_cache.borrow_mut();
            assert_eq!(cache.report().resident_bytes, resident_before);
            assert_eq!(cache.get(inode).map(|entry| &entry.inode), Some(&old_inode));
        }
        assert_eq!(inode_bytes(partition), charged);

        let late_damage = if damage_after_validation {
            let owner = child.borrow();
            let pool = owner.pool_runtime().pool();
            let birth = pool.raw_receipt_identity(DeviceIoClass::Data, inherited_chunk);
            assert!(birth.is_some());
            let member = std::fs::OpenOptions::new().write(true).open(&devices[0]).unwrap();
            member.write_all_at(&[old[0] ^ 1], inherited.payload_offset).unwrap();
            member.sync_data().unwrap();
            assert_eq!(pool.raw_receipt_identity(DeviceIoClass::Data, inherited_chunk), birth);
            Some((inherited.payload_offset, old))
        } else {
            None
        };
        let sibling_view = sibling_inode.map(|sibling| {
            primary.publish_open_read(sibling, 10, 1);
            let views = primary.open_file_reads.lock().unwrap();
            let view = views.iter().flatten().find(|view| view.dataset == *ROOT_DATASET_ID.as_bytes()
                && view.read.file.inode == sibling).expect("sibling detached view");
            let pin = view.read.source.pin().expect("admit the sibling read before selection");
            (sibling, pin, view.read.file)
        });
        let write_fault = std::env::var_os("TIDEFS_TEST_SELECTOR_WRITE_ERROR_MARKER");
        let runtime_fault = std::env::var_os("TIDEFS_TEST_SELECTOR_RUNTIME_ERROR").is_some();
        if case == RebakeCase::Select && (write_fault.is_some() || runtime_fault) {
            assert!(!hold_final_read && !(write_fault.is_some() && runtime_fault));
            let (sibling, pin, _) = sibling_view.expect("sibling view before selection");
            let arm = write_fault.as_ref().map(|marker| {
                assert!(!std::path::Path::new(marker).exists());
                let arm = std::env::var_os("TIDEFS_TEST_STALL_ARM").unwrap();
                std::fs::File::create_new(&arm).unwrap();
                arm
            });
            if runtime_fault {
                child.borrow_mut().pool_runtime_mut("arm Runtime-only root failure").unwrap()
                    .fail_next_root_sync_for_test(std::io::Error::from_raw_os_error(5));
                // The broad mutating borrow dropped both views. Rebind the
                // exact old inodes while the owner is still healthy.
                child.publish_open_read(inode, 9, 1);
                primary.publish_open_read(sibling, 10, 1);
                assert_eq!(child.open_file_reads.lock().unwrap().iter().flatten().count(), 2);
            }
            eprintln!("signed-rebake-selector: fault begin runtime_only={runtime_fault}");
            let result = try_select_and_install_file(&child, &mut validated, old_reference, inode, &demand);
            let Err(FileSystemError::PublishOutcomeUncertain {
                source: StoreError::Io { source: error, .. }, ..
            }) = result else {
                panic!("expected uncertain selector publication");
            };
            assert_eq!(error.raw_os_error(), Some(5));
            if let Some((marker, arm)) = write_fault.zip(arm) {
                assert!(std::path::Path::new(&marker).exists());
                std::fs::remove_file(arm).unwrap();
            }
            {
                let owner = child.borrow();
                let runtime = owner.pool_runtime();
                assert!(runtime.publication_requires_reopen());
                if runtime_fault {
                    assert!(!runtime.pool().mutation_requires_reopen());
                    assert!(runtime.pool().detached_member_source().unwrap().is_some());
                }
                assert_eq!(runtime.dataset_root(id), Some(&old_reference));
            }
            assert!(!has_view());
            // A fresh handle must not recreate either withdrawn view in the old owner.
            child.publish_open_read(inode, 19, 1);
            primary.publish_open_read(sibling, 20, 1);
            assert!(!has_view(), "fenced owner republished a detached view");
            assert!(child.read_open_range(inode, 19, 1, offset, len).unwrap().is_none());
            assert!(primary.read_open_range(sibling, 20, 1, 0, len).unwrap().is_none());
            eprintln!("signed-rebake-selector: fault end; both new views refused");
            drop(pin);
            drop(old_read);
            // Do not sync or clean-close this owner. Resolve authority on reopen.
            drop(child);
            drop(primary);
            let fs = open_child_read_only().unwrap();
            assert_eq!(fs.pool_runtime().dataset_root(id), Some(&staged));
            assert_eq!(fs.stat("/data").unwrap(), new_inode);
            assert_eq!(fs.read_file("/data").unwrap(), expected);
            assert_eq!(fs.pool_runtime().load_snapshot_root(snapshot_id).unwrap(), snapshot);
            drop(fs);
            assert_eq!(open(RecoveryPolicy::ReadOnly).read_file("/selector-guard").unwrap(), selector_guard);
            eprintln!("signed-rebake-selector: read-only successor and guard verified");
            return;
        }
        let mut select = || try_select_and_install_file(&child, &mut validated, old_reference, inode, &demand)
            .unwrap().expect("quiet signed install");
        eprintln!("signed-funded-rebake: commit begin");
        let (outcome, displaced) = if hold_final_read {
            let (sibling, pin, record) = sibling_view.expect("selector hold uses a pre-admitted sibling");
            let root_frame = child.borrow().pool_runtime().pool().raw_primary_store()
                .location_of(staged.object_key).unwrap().record_offset;
            std::fs::write(std::env::var_os("TIDEFS_TEST_STALL_EXACT_READ_OFFSET").unwrap(), root_frame.to_string()).unwrap();
            let gate = std::fs::OpenOptions::new().read(true).write(true)
                .open(std::env::var_os("TIDEFS_TEST_STALL_RELEASE").unwrap()).unwrap();
            let held = std::path::PathBuf::from(std::env::var_os("TIDEFS_TEST_STALL_READY").unwrap());
            assert!(!held.exists());
            std::fs::File::create_new(std::env::var_os("TIDEFS_TEST_STALL_ARM").unwrap()).unwrap();
            std::thread::scope(|scope| {
                let check = scope.spawn(|| {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
                    while !held.exists() {
                        assert!(std::time::Instant::now() < deadline, "selector did not reach typed-root read");
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    let observed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        assert!(child.read_open_range(inode, 9, 1, offset, len).unwrap().is_none());
                        assert!(primary.read_open_range(sibling, 10, 1, 0, len).unwrap().is_none());
                        let plan = MemberReadPlan::prepare_detached(pin,
                            FilesystemObjectKeyspace::new(ROOT_DATASET_ID), record, 0, len)
                            .unwrap().expect("pre-admitted sibling read");
                        assert_eq!(plan.read(None).unwrap().unwrap(), selector_guard);
                        eprintln!("signed-funded-rebake: held selector refused new pins; existing sibling pin read exact bytes");
                    }));
                    std::io::Write::write_all(&mut &gate, b"g").unwrap();
                    observed.unwrap();
                });
                let outcome = select();
                check.join().unwrap();
                outcome
            })
        } else {
            drop(sibling_view);
            select()
        };
        assert!(!has_view(), "selection cannot retain a Pool-wide detached view");
        let commit = validated.remaining_commit();
        eprintln!("signed-funded-rebake: commit end {commit:?}");
        assert_eq!(outcome, FilesystemReplacementOutcome::Selected);
        let displaced = displaced.expect("old cache entry follows its charge out of the owner");
        let resident_after = {
            let owner = child.try_borrow_mut().expect("cache disposal cannot hold the Pool owner");
            let mut cache = owner.filesystem.inode_cache.borrow_mut();
            assert!(cache.get(inode).is_none());
            cache.report().resident_bytes
        };
        assert!(resident_after < resident_before);
        let detached_weight = resident_before - resident_after;
        let after_unlink = inode_bytes(partition);
        assert!(
            after_unlink < charged,
            "empty resident table must return its backing"
        );
        assert!(
            after_unlink >= detached_weight,
            "displaced inode must retain its charge"
        );
        assert_eq!(inode_bytes(sibling_partition), sibling_credit);
        drop(displaced);
        assert_eq!(inode_bytes(partition), after_unlink - detached_weight);
        assert_eq!(inode_bytes(sibling_partition), sibling_credit);
        assert_eq!(commit.writes, 0);
        assert_eq!(commit.data_barriers, 0);
        assert_eq!(child.borrow().pool_runtime().dataset_root(id), Some(&staged));
        assert!(child
            .read_open_range(inode, 9, 1, offset, len)
            .unwrap()
            .is_none());
        if damage_after_validation {
            // Do not hand out a live view of the intentionally damaged file.
            drop(old_read);
        } else {
            let plan =
                MemberReadPlan::prepare_detached(old_read.0, keyspace, old_read.1, offset, len)
                    .unwrap()
                    .expect("admitted old mapping still readable");
            assert_eq!(plan.read(None).unwrap().unwrap(), read_expected);
            assert_eq!(child.borrow().stat("/data").unwrap(), new_inode);
            assert_eq!(child.borrow().read_file("/data").unwrap(), expected);
            child.publish_open_read(inode, 9, 1);
            assert_eq!(
                child
                    .open_file_reads
                    .lock()
                    .unwrap()
                    .iter()
                    .flatten()
                    .next()
                    .unwrap()
                    .read
                    .file,
                (&new_inode).into()
            );
            assert_eq!(
                child
                    .read_open_range(inode, 9, 1, offset, len)
                    .unwrap()
                    .unwrap(),
                read_expected
            );
        }
        {
            let mut owner = primary.borrow_mut();
            assert_eq!(
                owner.pool_runtime().dataset_root(ROOT_DATASET_ID),
                Some(&sibling_root)
            );
            assert!(owner.filesystem.in_transaction);
            assert!(owner.stat("/pending").is_ok());
            owner.rollback_transaction().unwrap();
        }
        primary.detach_filesystem(child).unwrap();
        primary.into_inner().close_mounted().unwrap();
        if let Some((offset, original)) = late_damage {
            // A fresh Pool import still selects the new typed root, but
            // named filesystem recovery must reread the inherited chunk.
            let cold = open(RecoveryPolicy::ReadOnly);
            let runtime = cold.pool_runtime();
            assert_eq!(runtime.dataset_root(id), Some(&staged));
            assert_eq!(runtime.load_root_reference(staged).unwrap(), encode_root_commit(&next));
            let frontier = runtime.pool().raw_member_next_records();
            drop(cold);
            let error = open_child_read_only().err().expect("damaged selected filesystem must refuse cold open");
            assert!(matches!(error, FileSystemError::Store(StoreError::InvalidOptions {
                reason: "strict read could not read every replicated placement target",
            })), "unexpected cold open error: {error:?}");

            // Repair only the deliberately flipped byte. The same canonical
            // root, receipt and frontier must now reopen without republishing.
            let member = std::fs::OpenOptions::new().write(true).open(&devices[0]).unwrap();
            member.write_all_at(&original, offset).unwrap();
            member.sync_data().unwrap();
            let restored = open_child_read_only().unwrap();
            assert_eq!(restored.pool_runtime().pool().raw_member_next_records(), frontier);
        }
        let fs = open_child_read_only().unwrap();
        let runtime = fs.pool_runtime();
        if hold.is_some() {
            assert_eq!(runtime.pool().get(DeviceIoClass::Data, guard_key).unwrap().as_deref(), Some(&b"source copy guard"[..]));
        }
        if case == RebakeCase::Select {
            assert_eq!(runtime.pool().get(DeviceIoClass::Data, sign_guard).unwrap().as_deref(), Some(&b"signing guard"[..]));
            assert_eq!(open(RecoveryPolicy::ReadOnly).read_file("/selector-guard").unwrap(), selector_guard);
        }
        assert_eq!(runtime.pool().get(DeviceIoClass::Data, foreground_key).unwrap().as_deref(), Some(&b"foreground guard"[..]));
        assert_eq!(runtime.dataset_root(id), Some(&staged));
        assert_eq!(fs.stat("/data").unwrap(), new_inode);
        assert_eq!(fs.read_file("/data").unwrap(), expected);
        assert_eq!(runtime.load_snapshot_root(snapshot_id).unwrap(), snapshot);
        let retained = decode_root_commit(
            &runtime
                .load_root_reference(snapshot.source_reference)
                .unwrap(),
        )
        .unwrap();
        let retained_state =
            load_state_from_transaction_pool_for_dataset(runtime.pool(), id, &retained, auth)
                .unwrap();
        let retained_inode = retained_state.inodes.get(&inode).unwrap();
        assert_eq!(retained_inode, &old_inode);
        assert_eq!(
            MountedContentReadAuthority::for_dataset(runtime.pool(), id)
                .read_all(inode, retained_inode)
                .unwrap(),
            expected
        );
        assert_eq!(
            runtime
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, old_key)
                .unwrap()
                .unwrap()
                .1,
            old_receipt
        );
        assert_eq!(
            runtime
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, new_key)
                .unwrap()
                .unwrap()
                .1,
            new_receipt
        );
    }

    #[test]
    fn lifecycle_transaction_identity_preserves_occupied_keys_and_advances_ring() {
        use tidefs_local_object_store::{
            DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, PoolConfig, PoolProperties,
            StoreOptions,
        };

        let dir = tempfile::tempdir().expect("temporary metadata store");
        let data = dir.path().join("data");
        let config = PoolConfig {
            name: "lifecycle-metadata".into(),
            root_path: dir.path().to_path_buf(),
            devices: vec![DeviceConfig {
                path: data.clone(),
                backing: DeviceBacking::DirectoryObjectStoreCompat,
                media_class: Default::default(),
                class: DeviceClass::Data,
                kind: DeviceKind::Single { path: data },
                encryption: None,
                compression: None,
            }],
        };
        let mut pool = Pool::create(
            config,
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .expect("new metadata Pool");
        let state = crate::recovery::initial_state();
        let keyspace = FilesystemObjectKeyspace::new(state.dataset_id());
        let auth = RootAuthenticationKey::demo_key();
        let first = 8;
        let occupied = keyspace.transaction_superblock(first);
        let partial = b"previous incomplete transaction".to_vec();
        pool.put_prepublication_metadata_batch(&[(occupied, partial.clone())])
            .expect("leave one durable metadata object without a manifest or root");
        // A mounted attempt can encounter the same occupied transaction.
        // Force both inode and directory records into its pending batch.
        let fake_prior = TransactionManifestRecord {
            transaction_id: first - 1,
            generation: 1,
            entries: Vec::new(),
        };
        let prior = AuthenticatedPredecessor {
            root_code: RootAuthenticationCode::ZERO,
            manifest: decode_indexed_transaction_manifest(&encode_transaction_manifest(&fake_prior)).unwrap(),
            pages: VerifiedPages::default(),
        };
        let (staged, objects) = stage_state_with_pool_at_transaction(
            &pool,
            &state,
            TransactionIdentity::VacantRingSuccessor(first),
            auth,
            Some(&prior),
            None,
            false,
            false,
        )
        .unwrap();
        let new = first + FILESYSTEM_ROOT_SLOT_COUNT;
        assert_eq!(staged.signed.transaction_id, new);
        let id = state.inodes.keys().copied().next().unwrap();
        assert_eq!(staged.writes.inodes, BTreeMap::from([(id, keyspace.transaction_inode(new, id))]));
        assert_eq!(staged.writes.directories, BTreeSet::from([id]));
        for (role, key) in [
            (
                TransactionManifestObjectRole::TransactionInode,
                keyspace.transaction_inode(new, id),
            ),
            (
                TransactionManifestObjectRole::TransactionDirectory,
                keyspace.transaction_directory(new, id),
            ),
        ] {
            let bytes = objects
                .iter()
                .find(|(k, _)| *k == key)
                .unwrap()
                .1
                .as_slice();
            let position = staged.successor_keys.as_ref().unwrap().position(&prior.manifest, key).unwrap();
            assert_eq!(staged.manifest_rows.entries[position], manifest_entry(role, key, bytes));
        }
        assert!(!objects.iter().any(|(key, _)| *key == occupied));
        let root = prepare_vacant_snapshot_transaction(&mut pool, &state, first, auth).unwrap();
        assert_eq!(root.transaction_id, first + 1);
        let root = prepare_state_with_pool_at_transaction_inner(
            &mut pool,
            &state,
            TransactionIdentity::VacantRingSuccessor(first),
            auth,
            None,
            None,
            false,
        )
        .unwrap()
        .signed;
        assert_eq!(root.transaction_id, first + FILESYSTEM_ROOT_SLOT_COUNT);
        assert_eq!(root.slot, root_slot_for_transaction(first));
        assert_eq!(
            get_pool_transaction_metadata(&pool, occupied).unwrap(),
            Some(partial)
        );

        let page_tx = first + 20;
        let manifest = keyspace.transaction_manifest(page_tx);
        let logical = vec![0x81; 36 + 100_000 * 44];
        let mut batch = PoolTransactionMetadataBatch::new(&pool);
        manifest_pages::write(keyspace, page_tx, &logical, None, |key, page| {
            batch.put_transaction_metadata(key, page)
        })
        .unwrap();
        let pending = batch.pending;
        let (_, mut pages) =
            manifest_page_keys(keyspace, page_tx, &pending[&manifest], Some(100_000))
                .unwrap()
                .unwrap();
        let lone_page = pages.nth(1).unwrap();
        let payload = vec![0x42; pending[&lone_page].len()];
        pool.put_prepublication_metadata_batch(&[(lone_page, payload.clone())])
            .expect("leave one durable manifest page without its marker");
        assert_eq!(
            get_pool_transaction_metadata(&pool, manifest).unwrap(),
            None
        );
        let batch = PoolTransactionMetadataBatch { pending, ..PoolTransactionMetadataBatch::new(&pool) };
        assert!(batch.pending.contains_key(&lone_page));
        assert!(!batch.transaction_keys_are_vacant().unwrap());
        assert_eq!(
            get_pool_transaction_metadata(batch.pool, lone_page).unwrap(),
            Some(payload)
        );
        assert_eq!(
            get_pool_transaction_metadata(batch.pool, manifest).unwrap(),
            None
        );

        // Unlike a transaction-keyed manifest page, an extent page must not
        // force another transaction number. It still has to pass the seal.
        let map = {
            let mut map = tidefs_extent_map::ExtentMap::new();
            for i in 0..400 { map.allocate(i * 8192, 4096).unwrap(); }
            map
        };
        let encoded = crate::transaction_extent_map::encode_storage(InodeId(7), first, &map).unwrap();
        let bytes = &encoded.pages[0];
        let key = crate::transaction_extent_map::object_key(keyspace, bytes);
        pool.put_prepublication_metadata_batch(&[(key, bytes.clone())]).unwrap();
        let receipt = pool.get_with_current_receipt(DeviceIoClass::Metadata, key).unwrap().unwrap();
        let mut batch = PoolTransactionMetadataBatch::new(&pool);
        batch.put_extent_page(key, bytes).unwrap();
        assert!(batch.transaction_keys_are_vacant().unwrap());
        let retry = batch.into_entries();
        assert_eq!(retry, [(key, bytes.clone())]);
        pool.put_prepublication_metadata_batch(&retry).unwrap();
        assert_eq!(pool.get_with_current_receipt(DeviceIoClass::Metadata, key).unwrap(), Some(receipt.clone()));
        let mut batch = PoolTransactionMetadataBatch::new(&pool);
        batch.put_extent_page(key, b"conflict").unwrap();
        assert!(batch.transaction_keys_are_vacant().unwrap());
        let conflicting = batch.into_entries();
        assert!(pool.put_prepublication_metadata_batch(&conflicting).is_err());
        assert_eq!(pool.get_with_current_receipt(DeviceIoClass::Metadata, key).unwrap(), Some(receipt));
    }

    #[test]
    fn paged_transaction_manifest_survives_reopen_and_never_authenticates_bad_pages() {
        let dir = tempfile::tempdir().expect("temporary metadata store");
        let options = tidefs_local_object_store::StoreOptions {
            max_segment_bytes: 4 * 1024 * 1024,
            ..tidefs_local_object_store::StoreOptions::durable()
        };
        let mut store = LocalObjectStore::open_with_options(dir.path(), options.clone()).unwrap();
        let keyspace = FilesystemObjectKeyspace::new(DatasetId::from_bytes(crate::ROOT_DATASET_ID));
        let key = keyspace.transaction_manifest(7);
        let count = 99_231;
        let manifest = TransactionManifestRecord {
            transaction_id: 7,
            generation: 9,
            entries: (0_u64..count)
                .map(|id| {
                    manifest_entry(
                        TransactionManifestObjectRole::TransactionInode,
                        ObjectKey::from_name(id.to_le_bytes()),
                        b"authenticated inode entry",
                    )
                })
                .collect(),
        };
        let bytes = encode_transaction_manifest(&manifest);
        assert_eq!(bytes.len(), 4_366_200);
        assert!(bytes.len() as u64 > options.max_object_bytes());
        let superblock_key = keyspace.transaction_superblock(7);
        store.put_transaction_metadata(superblock_key, b"superblock").unwrap();
        manifest_pages::write(keyspace, 7, &bytes, None, |key, page| {
            store.put_transaction_metadata(key, page)
        })
        .unwrap();
        let inline_key = keyspace.transaction_manifest(8);
        let inline = encode_transaction_manifest(&TransactionManifestRecord {
            transaction_id: 8,
            generation: 10,
            entries: Vec::new(),
        });
        manifest_pages::write(keyspace, 8, &inline, None, |key, page| {
            store.put_transaction_metadata(key, page)
        })
        .unwrap();
        store.sync_all().unwrap();
        drop(store);
        let mut store = LocalObjectStore::open_with_options(dir.path(), options).unwrap();
        assert_eq!(store.get(inline_key).unwrap().unwrap(), inline);
        let marker = store.get(key).unwrap().unwrap();
        let (_, pages) = manifest_page_keys(keyspace, 7, &marker, Some(count))
            .unwrap()
            .unwrap();
        let pages: Vec<_> = pages.collect();
        assert!(pages.len() >= 5);
        let auth_key = RootAuthenticationKey::demo_key();
        let authentication = root_authentication_record_for_bytes(b"superblock", Some(&bytes));
        let root = sign_root_commit(
            &RootCommitRecord {
                slot: root_slot_for_transaction(7),
                transaction_id: 7,
                generation: 9,
                next_inode_id: 2,
                inode_count: 1,
                superblock_checksum: checksum64(b"superblock"),
                manifest_checksum: checksum64(&bytes),
                manifest_entry_count: count,
                root_authentication: Some(authentication),
            },
            auth_key,
        )
        .unwrap();
        use crate::recovery::{read_authenticated_transaction_envelope, TransactionEnvelopePart};
        let reread = |store: &LocalObjectStore| -> Result<_> {
            read_authenticated_transaction_envelope(&root, auth_key, keyspace, |_, key| {
                Ok(store.get(key)?)
            })
        };
        let (superblock, decoded, observed) = reread(&store).unwrap();
        assert_eq!(superblock, b"superblock");
        assert_eq!(decoded.entries, manifest.entries);
        assert_eq!(observed, pages);
        let mut tampered = root.clone();
        tampered.manifest_entry_count += 1;
        assert!(matches!(
            read_authenticated_transaction_envelope(&tampered, auth_key, keyspace, |_, _| {
                panic!("a root with an invalid authentication code issued a read")
            }),
            Err(FileSystemError::CorruptState {
                reason: "root authentication code does not validate root commit",
            })
        ));
        let mut issued = Vec::new();
        let limited = read_authenticated_transaction_envelope(&root, auth_key, keyspace, |part, key| {
            if part == TransactionEnvelopePart::Page && Some(&key) == pages.last() {
                return Err(FileSystemError::CorruptState { reason: "fixture page grant exhausted" });
            }
            issued.push(key);
            Ok(store.get(key)?)
        });
        assert!(matches!(limited, Err(FileSystemError::CorruptState {
            reason: "fixture page grant exhausted",
        })));
        assert!(issued.into_iter().eq([superblock_key, key].into_iter()
            .chain(pages.iter().copied().take(pages.len() - 1))));
        let summary = root.summary();
        let retained = crate::recovery::object_keys_for_committed_root_summary_in_keyspace(
            &mut store, &summary, auth_key, keyspace,
        )
        .unwrap();
        assert!(pages.iter().all(|page| retained.contains(page)));
        let original = store.get(pages[4]).unwrap().unwrap();
        let mut altered = original.clone();
        altered[0] ^= 1;
        store.put(pages[4], &altered).unwrap();
        assert!(matches!(
            reread(&store),
            Err(FileSystemError::CorruptState {
                reason: "transaction manifest checksum does not match root commit"
            })
        ));
        assert!(
            crate::recovery::object_keys_for_committed_root_summary_in_keyspace(
                &mut store, &summary, auth_key, keyspace,
            )
            .is_err()
        );
        store.delete(pages[4]).unwrap();
        assert!(matches!(
            reread(&store),
            Err(FileSystemError::CorruptState {
                reason: "filesystem transaction manifest page is missing"
            })
        ));
        assert!(manifest_page_keys(keyspace, 7, &marker, Some(count + 1)).is_err());
    }

    #[test]
    fn paged_manifest_retains_exact_predecessor_bytes_after_an_early_insert() {
        let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
        let fixture = tempfile::tempdir().unwrap();
        let mut store = LocalObjectStore::open(fixture.path()).unwrap();
        let mut logical = TransactionManifestRecord {
            transaction_id: 7,
            generation: 7,
            entries: (1u64..160_001)
                .map(|n| {
                    manifest_entry(
                        TransactionManifestObjectRole::TransactionInode,
                        ObjectKey::from_name(n.to_le_bytes()),
                        b"record",
                    )
                })
                .collect(),
        };
        let original = encode_transaction_manifest(&logical);
        manifest_pages::write(keyspace, 7, &original, None, |key, page| {
            store.put_transaction_metadata(key, page)
        })
        .unwrap();
        let stored = store
            .get(keyspace.transaction_manifest(7))
            .unwrap()
            .unwrap();
        let (_, prior_keys) = manifest_page_keys(keyspace, 7, &stored, Some(160_000))
            .unwrap()
            .unwrap();
        let prior_keys: BTreeSet<_> = prior_keys.collect();
        let mut pages = Vec::new();
        let restored = manifest_pages::read(
            stored,
            7,
            Some(160_000),
            |page| Ok(store.get(page.key(keyspace))?),
            |page, range| pages.push((page, range)),
        )
        .unwrap();
        assert_eq!(restored, original);
        let exact = VerifiedPages::from_authenticated(restored, pages);
        logical.transaction_id = 8;
        logical.generation = 8;
        logical.entries.insert(
            1,
            manifest_entry(
                TransactionManifestObjectRole::TransactionInode,
                ObjectKey::from_name(0u64.to_le_bytes()),
                b"inserted",
            ),
        );
        let successor = encode_transaction_manifest(&logical);
        let mut appended = BTreeMap::<ObjectKey, Vec<u8>>::new();
        manifest_pages::write(keyspace, 8, &successor, Some(&exact), |key, page| {
            assert!(appended.insert(key, page.to_vec()).is_none());
            Ok(())
        })
        .unwrap();
        let marker_key = keyspace.transaction_manifest(8);
        let marker = appended[&marker_key].clone();
        let (_, successor_keys) = manifest_page_keys(keyspace, 8, &marker, Some(160_001))
            .unwrap()
            .unwrap();
        let successor_keys: BTreeSet<_> = successor_keys.collect();
        let shared = *prior_keys
            .intersection(&successor_keys)
            .next()
            .expect("an early insert must not move all page boundaries");
        assert!(!appended.contains_key(&shared));
        assert!(appended.values().map(Vec::len).sum::<usize>() < successor.len() / 4);
        let unknown =
            read_transaction_manifest_payload(keyspace, 8, marker.clone(), Some(160_001), |key| {
                Ok(appended.get(&key).cloned())
            });
        assert!(
            unknown.is_err(),
            "pending bytes alone do not authorize a predecessor page"
        );
        let staged = manifest_pages::read(
            marker.clone(),
            8,
            Some(160_001),
            |page| {
                Ok(appended
                    .get(&page.key(keyspace))
                    .cloned()
                    .or_else(|| exact.get(page).map(<[u8]>::to_vec)))
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(staged, successor);
        for (key, page) in &appended {
            store.put_transaction_metadata(*key, page).unwrap();
        }
        store.sync_all().unwrap();
        drop(store);
        let mut store = LocalObjectStore::open(fixture.path()).unwrap();
        let cold =
            read_transaction_manifest_payload(keyspace, 8, marker.clone(), Some(160_001), |key| {
                Ok(store.get(key)?)
            })
            .unwrap();
        assert_eq!(cold, successor);
        let auth = RootAuthenticationKey::demo_key();
        let protect = |store: &mut LocalObjectStore, tx, bytes: &[u8], count| {
            let root = sign_root_commit(
                &RootCommitRecord {
                    slot: root_slot_for_transaction(tx),
                    transaction_id: tx,
                    generation: tx,
                    next_inode_id: 2,
                    inode_count: 1,
                    superblock_checksum: checksum64(b"superblock"),
                    manifest_checksum: checksum64(bytes),
                    manifest_entry_count: count,
                    root_authentication: Some(root_authentication_record_for_bytes(
                        b"superblock",
                        Some(bytes),
                    )),
                },
                auth,
            )
            .unwrap();
            crate::recovery::object_keys_for_committed_root_summary_in_keyspace(
                store,
                &root.summary(),
                auth,
                keyspace,
            )
        };
        let snapshot_keys = protect(&mut store, 7, &original, 160_000).unwrap();
        let live_keys = protect(&mut store, 8, &successor, 160_001).unwrap();
        assert!(snapshot_keys.contains(&shared) && live_keys.contains(&shared));
        assert!(prior_keys
            .difference(&successor_keys)
            .all(|key| snapshot_keys.contains(key) && !live_keys.contains(key)));
        store.delete(shared).unwrap();
        assert!(protect(&mut store, 7, &original, 160_000).is_err());
        assert!(protect(&mut store, 8, &successor, 160_001).is_err());
        let mut invalid = marker;
        invalid[16..24].copy_from_slice(&9u64.to_le_bytes());
        assert!(manifest_page_keys(keyspace, 8, &invalid, Some(160_001)).is_err());
    }

    #[test]
    fn clean_metadata_reuse_skips_live_state_divergence() {
        let inode_key = ObjectKey::from_name("prior-clean-inode");
        let committed = b"committed inode bytes";
        let manifest = TransactionManifestRecord {
            transaction_id: 7,
            generation: 9,
            entries: vec![manifest_entry(
                TransactionManifestObjectRole::TransactionInode,
                inode_key,
                committed,
            )],
        };
        let index = decode_indexed_transaction_manifest(&encode_transaction_manifest(&manifest))
            .expect("index prior manifest");

        let reused = index
            .matching_metadata_entry(
                inode_key,
                TransactionManifestObjectRole::TransactionInode,
                committed,
                "missing",
            )
            .expect("check matching committed inode")
            .expect("reuse matching committed inode");
        assert_eq!(reused, manifest.entries[0]);

        let divergent = index
            .matching_metadata_entry(
                inode_key,
                TransactionManifestObjectRole::TransactionInode,
                b"untracked live mutation",
                "missing",
            )
            .expect("check divergent committed inode");
        assert!(divergent.is_none(), "divergent metadata must be rewritten");
    }

    #[test]
    fn clean_content_reuse_stops_at_its_committed_inode() {
        let content_key = ObjectKey::from_name("prior-content");
        let chunk_key = ObjectKey::from_name("prior-content-chunk");
        let inode_key = ObjectKey::from_name("prior-content-inode");
        let other_inode_key = ObjectKey::from_name("other-inode");
        let manifest = TransactionManifestRecord {
            transaction_id: 11,
            generation: 13,
            entries: vec![
                manifest_entry(
                    TransactionManifestObjectRole::VersionedContent,
                    content_key,
                    b"content manifest",
                ),
                manifest_entry(
                    TransactionManifestObjectRole::VersionedContentChunk,
                    chunk_key,
                    b"content chunk",
                ),
                manifest_entry(
                    TransactionManifestObjectRole::TransactionInode,
                    inode_key,
                    b"inode",
                ),
                manifest_entry(
                    TransactionManifestObjectRole::TransactionInode,
                    other_inode_key,
                    b"other inode",
                ),
            ],
        };
        let index = decode_indexed_transaction_manifest(&encode_transaction_manifest(&manifest))
            .expect("index prior manifest");

        let entries = index
            .content_entries_between(content_key, inode_key)
            .expect("reuse exact content span");
        assert_eq!(entries, &manifest.entries[..2]);

        let error = index
            .content_entries_between(content_key, other_inode_key)
            .expect_err("content span must not cross its owning inode");
        assert!(matches!(
            error,
            FileSystemError::CorruptState {
                reason: "clean inode content entries do not terminate at their owning inode"
            }
        ));
    }
}
