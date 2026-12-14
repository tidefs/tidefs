// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Snapshot lifecycle extensions: clones, bookmarks, and holds.
//!
//! ZFS snapshot management is richer than basic create/delete/rollback.
//! This module adds:
//! - **Clones**: Writable snapshot forks that share blocks with an origin.
//!   Fundamental for VM/container provisioning (test environments, CI, dev workspaces).
//! - **Bookmarks**: Lightweight snapshot references without data retention.
//!   Used as anchors for incremental replication.
//! - **Holds**: Temporary deletion-prevention locks for backup windows.
//!
//! Implementation note: clones and bookmarks are stored as `SnapshotRecord`
//! entries with `SnapshotKind::Clone` / `SnapshotKind::Bookmark` in the
//! existing snapshot catalog. This exposes the current local lifecycle surface
//! while TFR-010 still tracks the unfinished deadlist, send/receive, and
//! reclaim authority model.

use crate::deadlist::DeadlistReleasedRoot;
use crate::error::FileSystemError;
use crate::helpers::snapshot_name_bytes;
use crate::records::{SnapshotKind, SnapshotRecord};
use crate::types::SnapshotSummary;
use crate::LocalFileSystem;
use crate::Result;
use crate::ROOT_INODE_ID;
#[cfg(feature = "replication-io")]
use std::fmt::Write as _;
use std::ops::ControlFlow;
use tidefs_dataset_lifecycle::{
    DatasetCatalog, DatasetFlags, DatasetId, DatasetType, LifecycleRootIdentityV1, SyncGuarantee,
    TraversalRoot, TraversalRootType,
};
use tidefs_local_object_store::SnapshotDeadObjectCandidate;
use tidefs_pool_runtime::DatasetRootRef;
#[cfg(feature = "replication-io")]
use tidefs_send_stream::{Id128 as Vfssend2Id128, SnapshotMutation, SnapshotMutationKind};

// ---------------------------------------------------------------------------
// Public summary types
// ---------------------------------------------------------------------------

/// Summary returned by clone operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CloneSummary {
    pub name: String,
    pub origin: String,
    pub source_transaction_id: u64,
    pub source_generation: u64,
    pub created_at_generation: u64,
}

/// Summary returned by bookmark operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BookmarkSummary {
    pub name: String,
    pub source_snapshot: String,
    pub source_transaction_id: u64,
    pub source_generation: u64,
    pub created_at_generation: u64,
}

/// Lightweight hold descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HoldInfo {
    pub snapshot_name: String,
    pub hold_count: u32,
    pub kind: SnapshotKind,
    pub hold_tag: Option<String>,
}

impl std::fmt::Display for HoldInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.kind {
            SnapshotKind::Snapshot => "snapshot",
            SnapshotKind::Clone => "clone",
            SnapshotKind::Bookmark => "bookmark",
        };
        write!(
            f,
            "snapshot hold '{}' kind={kind} holds={}",
            self.snapshot_name, self.hold_count
        )?;
        if let Some(tag) = &self.hold_tag {
            write!(f, " tag={tag}")?;
        }
        Ok(())
    }
}

/// Result of promoting a clone to an independent snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromoteReport {
    pub name: String,
    pub previous_origin: String,
    pub generation: u64,
}

/// Deferred deletion reported when a received snapshot mutation hits a hold.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(feature = "replication-io")]
pub struct SnapshotDeletionDeferral {
    pub name: String,
    pub root_id: Vfssend2Id128,
    pub kind: SnapshotKind,
    pub hold_count: u32,
    pub hold_tag: Option<String>,
}

/// Deadlist derivation failure recorded after a received delete committed.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(feature = "replication-io")]
pub struct SnapshotDeletionDeadlistDeferral {
    pub name: String,
    pub root_id: Vfssend2Id128,
    pub kind: SnapshotKind,
    pub source_transaction_id: u64,
    pub source_generation: u64,
    pub reason: String,
}

/// Result of applying a received VFSSEND2 snapshot-record mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(feature = "replication-io")]
pub enum SnapshotMutationApplyReport {
    Promoted(PromoteReport),
    Deleted(SnapshotSummary),
    DeletedWithDeferredDeadlist {
        summary: SnapshotSummary,
        deadlist: SnapshotDeletionDeadlistDeferral,
    },
    DeleteDeferred(SnapshotDeletionDeferral),
}

/// Retention policy for regular local snapshots.
///
/// Clones and bookmarks are catalog entries, but retention pruning only applies
/// to `SnapshotKind::Snapshot` records. Held snapshots are reported and skipped.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SnapshotRetentionPolicy {
    /// Keep at most this many newest regular snapshots. Older held snapshots
    /// remain protected and can make the effective count exceed this value.
    pub max_count: Option<usize>,
    /// Delete regular snapshots older than this many filesystem generations.
    pub max_age_generations: Option<u64>,
}

impl SnapshotRetentionPolicy {
    pub const fn keep_all() -> Self {
        Self {
            max_count: None,
            max_age_generations: None,
        }
    }

    pub const fn retain_latest(max_count: usize) -> Self {
        Self {
            max_count: Some(max_count),
            max_age_generations: None,
        }
    }

    pub const fn retain_generations(max_age_generations: u64) -> Self {
        Self {
            max_count: None,
            max_age_generations: Some(max_age_generations),
        }
    }
}

/// Result returned by snapshot retention pruning.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotRetentionReport {
    pub policy: SnapshotRetentionPolicy,
    pub evaluated_at_generation: u64,
    pub published_generation: u64,
    pub pruned_snapshots: Vec<SnapshotSummary>,
    pub retained_snapshots: Vec<SnapshotSummary>,
    pub skipped_held_snapshots: Vec<SnapshotSummary>,
    pub excluded_catalog_entries: usize,
}

impl std::fmt::Display for SnapshotRetentionReport {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn names(snapshots: &[SnapshotSummary]) -> String {
            if snapshots.is_empty() {
                return "-".into();
            }
            snapshots.iter().map(|snapshot| snapshot.name.as_str()).collect::<Vec<_>>().join(",")
        }
        let keep_latest = self.policy.max_count.map(|count| count.to_string()).unwrap_or_else(|| "-".into());
        let max_age_generations = self.policy.max_age_generations.map(|age| age.to_string()).unwrap_or_else(|| "-".into());
        write!(out,
            "snapshot retention prune evaluated gen {} -> published gen {} (keep_latest={keep_latest}, max_age_generations={max_age_generations}, pruned={}, retained={}, skipped held={}, excluded catalog entries={})\npruned snapshots: {}\nretained snapshots: {}\nskipped held snapshots: {}",
            self.evaluated_at_generation, self.published_generation,
            self.pruned_snapshots.len(), self.retained_snapshots.len(),
            self.skipped_held_snapshots.len(), self.excluded_catalog_entries,
            names(&self.pruned_snapshots), names(&self.retained_snapshots), names(&self.skipped_held_snapshots),
        )
    }
}

/// A nonempty offline prune selection verified against the read-only root.
#[derive(Debug)]
pub struct SnapshotPruneAdmission {
    policy: SnapshotRetentionPolicy,
    targets: Vec<(String, DatasetRootRef)>,
}

pub(crate) fn snapshot_record_retains_data(record: &SnapshotRecord) -> bool {
    matches!(record.kind, SnapshotKind::Snapshot | SnapshotKind::Clone)
}

pub(crate) fn snapshot_record_display_name(record: &SnapshotRecord) -> String {
    String::from_utf8_lossy(&record.name).into_owned()
}

#[cfg(feature = "replication-io")]
pub(crate) fn snapshot_record_root_id(record: &SnapshotRecord) -> Vfssend2Id128 {
    let mut id = [0u8; 16];
    id[0..8].copy_from_slice(&record.root.transaction_id.to_le_bytes());
    id[8..16].copy_from_slice(&record.root.generation.to_le_bytes());
    id
}

#[cfg(feature = "replication-io")]
fn snapshot_root_id_hex(root_id: &Vfssend2Id128) -> String {
    let mut out = String::with_capacity(32);
    for byte in root_id {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

const FILESYSTEM_SNAPSHOT_DATASET_ID_DOMAIN: &[u8] =
    b"tidefs.local-filesystem.snapshot-dataset-id.v1";

#[cfg(feature = "replication-io")]
pub(crate) fn snapshot_record_catalog_name(record: &SnapshotRecord) -> String {
    snapshot_record_catalog_name_for_dataset(record, "root")
}

pub(crate) fn snapshot_record_catalog_name_for_dataset(
    record: &SnapshotRecord,
    source_dataset_path: &str,
) -> String {
    format!(
        "{source_dataset_path}@{}",
        snapshot_record_display_name(record)
    )
}

#[cfg(any(feature = "replication-io", test))]
pub(crate) fn snapshot_record_dataset_id(record: &SnapshotRecord) -> DatasetId {
    snapshot_record_dataset_id_for_dataset(record, tidefs_pool_runtime::ROOT_DATASET_ID)
}

pub(crate) fn snapshot_record_dataset_id_for_dataset(
    record: &SnapshotRecord,
    source_dataset_id: DatasetId,
) -> DatasetId {
    let display_name = snapshot_record_display_name(record);
    let mut id_bytes = [0u8; 16];
    let hash = if source_dataset_id == tidefs_pool_runtime::ROOT_DATASET_ID {
        blake3::hash(display_name.as_bytes())
    } else {
        let mut hasher = blake3::Hasher::new();
        hasher.update(FILESYSTEM_SNAPSHOT_DATASET_ID_DOMAIN);
        hasher.update(source_dataset_id.as_bytes());
        hasher.update(display_name.as_bytes());
        hasher.finalize()
    };
    id_bytes.copy_from_slice(&hash.as_bytes()[..16]);
    DatasetId::from_bytes(id_bytes)
}

pub(crate) fn snapshot_record_source_reference_for_dataset(
    record: &SnapshotRecord,
    source_dataset_id: DatasetId,
) -> tidefs_pool_runtime::DatasetRootRef {
    let bytes = crate::encoding::encode_root_commit(&crate::recovery::root_commit_from_summary(
        &record.root,
    ));
    tidefs_pool_runtime::PoolRuntime::dataset_root_reference(
        source_dataset_id,
        tidefs_pool_runtime::DatasetRootKind::Filesystem,
        record.root.generation,
        &bytes,
    )
}

pub(crate) fn snapshot_record_typed_root_for_dataset(
    record: &SnapshotRecord,
    source_dataset_id: DatasetId,
) -> Result<tidefs_pool_runtime::SnapshotRoot> {
    if record.root.transaction_id == 0 {
        return Err(FileSystemError::CorruptState {
            reason: "snapshot committed root has a zero transaction id",
        });
    }
    tidefs_pool_runtime::SnapshotRoot::new(
        record.created_at_generation,
        snapshot_record_source_reference_for_dataset(record, source_dataset_id),
    )
    .map_err(FileSystemError::from)
}

pub(crate) fn snapshot_record_catalog_flags(record: &SnapshotRecord) -> DatasetFlags {
    let flags = DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS);
    if record.kind == SnapshotKind::Clone {
        flags.union(DatasetFlags::CLONE)
    } else {
        flags
    }
}

pub(crate) fn lifecycle_traversal_root(
    logical_root_handle: u64,
    generation: u64,
) -> Result<TraversalRoot> {
    let root_identity = LifecycleRootIdentityV1::new(logical_root_handle, generation).ok_or(
        FileSystemError::CorruptState {
            reason: "snapshot committed root has a zero transaction id",
        },
    )?;
    Ok(TraversalRoot::new(
        TraversalRootType::SnapshotCatalog,
        root_identity,
        0,
    ))
}

pub(crate) fn snapshot_catalog_entry_matches(
    catalog: &DatasetCatalog,
    record: &SnapshotRecord,
    source_dataset_path: &str,
    source_dataset_id: DatasetId,
) -> bool {
    if !snapshot_record_retains_data(record) {
        return true;
    }

    let catalog_name = snapshot_record_catalog_name_for_dataset(record, source_dataset_path);
    let Ok(dataset_id) = catalog.snapshot_lookup(&catalog_name) else {
        return false;
    };
    let Some((path, _parent, dataset_type, creation_txg, flags, _lifecycle_state)) =
        catalog.get_by_id(&dataset_id)
    else {
        return false;
    };

    dataset_id == snapshot_record_dataset_id_for_dataset(record, source_dataset_id)
        && path == catalog_name
        && dataset_type == DatasetType::Snapshot
        && creation_txg == record.root.generation
        && flags.contains(DatasetFlags::CLONE)
            == snapshot_record_catalog_flags(record).contains(DatasetFlags::CLONE)
        && flags.contains(DatasetFlags::READONLY)
        && flags.contains(DatasetFlags::CHECKSUMS)
        && catalog.lineage_parent(&path).ok().flatten() == Some(source_dataset_id)
}

pub(crate) fn reconcile_snapshot_record_catalog_entry(
    catalog: &mut DatasetCatalog,
    record: &SnapshotRecord,
    source_dataset_path: &str,
    source_dataset_id: DatasetId,
) -> Result<bool> {
    if !snapshot_record_retains_data(record) {
        return Ok(false);
    }

    let catalog_name = snapshot_record_catalog_name_for_dataset(record, source_dataset_path);
    let mut changed = false;

    if catalog.contains(&catalog_name)
        && !snapshot_catalog_entry_matches(catalog, record, source_dataset_path, source_dataset_id)
    {
        catalog
            .destroy(&catalog_name)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "snapshot authority catalog entry could not be replaced",
            })?;
        changed = true;
    }

    if !catalog.contains(&catalog_name) {
        catalog
            .create(
                &catalog_name,
                snapshot_record_dataset_id_for_dataset(record, source_dataset_id),
                DatasetType::Snapshot,
                record.root.generation,
                vec![],
                snapshot_record_catalog_flags(record),
                SyncGuarantee::default(),
            )
            .map_err(|_| FileSystemError::CorruptState {
                reason: "snapshot authority catalog entry could not be created",
            })?;
        catalog
            .set_lineage_parent(&catalog_name, source_dataset_id)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "snapshot authority lineage parent could not be recorded",
            })?;
        changed = true;
    }

    Ok(changed)
}

pub(crate) fn remove_snapshot_record_catalog_entry(
    catalog: &mut DatasetCatalog,
    record: &SnapshotRecord,
    source_dataset_path: &str,
) -> Result<bool> {
    if !snapshot_record_retains_data(record) {
        return Ok(false);
    }

    let catalog_name = snapshot_record_catalog_name_for_dataset(record, source_dataset_path);
    if !catalog.contains(&catalog_name) {
        return Ok(false);
    }
    catalog
        .destroy(&catalog_name)
        .map_err(|_| FileSystemError::CorruptState {
            reason: "snapshot authority catalog entry could not be removed",
        })?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Clone operations
// ---------------------------------------------------------------------------

impl LocalFileSystem {
    /// Collect the primary inventory and the visible secondary engines under
    /// one Pool turn. Do not select or attach a filesystem to list it.
    pub(crate) fn list_attached_snapshots_checked(
        &self,
        secondary: &[[u8; 16]],
        qualify_origin: bool,
    ) -> Result<Vec<SnapshotDescriptor>> {
        let mut snapshots = Vec::new();
        let mut expected = std::collections::BTreeMap::new();
        let mut append = |engine: &crate::FilesystemDatasetEngine| -> Result<()> {
            let path = &engine.mounted_dataset_path;
            let id = DatasetId::from_bytes(engine.mounted_dataset_id);
            expected.insert(id, checked_snapshot_catalog_names(&self.store, &engine.state, path, id)?);
            snapshots.extend(engine.state.snapshots.values().map(|record| {
                let mut descriptor = snapshot_descriptor(record);
                if path != "root" {
                    descriptor.name = format!("{path}@{}", descriptor.name);
                    // JSON matches the exported selector. Human output keeps
                    // its existing local origin spelling.
                    if qualify_origin {
                        descriptor.origin = descriptor.origin.map(|origin| format!("{path}@{origin}"));
                    }
                }
                descriptor
            }));
            Ok(())
        };
        append(&self.filesystem)?;
        for id in secondary {
            // Managed root mounts also appear in the mount registry.
            if *id == self.mounted_dataset_id() {
                continue;
            }
            let engine = self.parked_filesystems.get(id).ok_or(FileSystemError::CorruptState {
                reason: "mounted filesystem is missing from the Pool owner",
            })?;
            append(engine)?;
        }
        ensure_no_orphan_snapshot_entries(&self.store, |id| expected.get(&id).map(Vec::as_slice))?;
        Ok(snapshots)
    }

    pub(crate) fn ensure_snapshot_authority_consistent(&self) -> Result<()> {
        ensure_snapshot_authority_consistent(
            &self.store,
            &self.state,
            self.mounted_dataset_path(),
            DatasetId::from_bytes(self.mounted_dataset_id()),
        )
    }

    pub(crate) fn ensure_snapshot_record_authority(&self, record: &SnapshotRecord) -> Result<()> {
        self.ensure_snapshot_record_catalog_authority(record)?;
        self.ensure_snapshot_record_typed_root(record)
    }

    pub(crate) fn scrub_snapshot_record_authority(&self, record: &SnapshotRecord) -> Result<()> {
        use tidefs_pool_runtime::{DatasetRootKind, PoolRuntime};

        self.ensure_snapshot_record_catalog_authority(record)?;
        let source_id = DatasetId::from_bytes(self.mounted_dataset_id());
        let id = snapshot_record_dataset_id_for_dataset(record, source_id);
        let snapshot = snapshot_record_typed_root_for_dataset(record, source_id)?;
        let expected = PoolRuntime::dataset_root_reference(
            id, DatasetRootKind::Snapshot, snapshot.snapshot_generation, &snapshot.encode(),
        );
        if self.store.dataset_root(id) != Some(&expected) {
            return Err(FileSystemError::CorruptState {
                reason: "snapshot authority typed root does not match snapshot record",
            });
        }
        self.store.verify_scrub_root(expected)?;
        self.store.verify_scrub_root(snapshot.source_reference)?;
        Ok(())
    }

    fn ensure_snapshot_record_catalog_authority(&self, record: &SnapshotRecord) -> Result<()> {
        if !snapshot_record_retains_data(record) {
            return Err(FileSystemError::CorruptState {
                reason: "snapshot authority record does not retain data",
            });
        }
        let source_dataset_id = DatasetId::from_bytes(self.mounted_dataset_id());
        if !snapshot_catalog_entry_matches(
            self.dataset_catalog(),
            record,
            self.mounted_dataset_path(),
            source_dataset_id,
        ) {
            return Err(FileSystemError::CorruptState {
                reason: "snapshot authority catalog entry does not match snapshot record",
            });
        }
        Ok(())
    }

    fn ensure_snapshot_record_typed_root(&self, record: &SnapshotRecord) -> Result<()> {
        ensure_snapshot_record_typed_root(
            &self.store, record, DatasetId::from_bytes(self.mounted_dataset_id()),
        )
    }

    /// Drop only derived state, after the catalog removal has committed.
    pub(super) fn forget_released_snapshot_allocation(&mut self, record: &SnapshotRecord) {
        let retained = self.filesystem.state.snapshots.values()
            .filter(|entry| snapshot_record_retains_data(entry))
            .map(|entry| &entry.root);
        self.filesystem.authenticated_content_allocation_cache
            .forget_released_root(&record.root, retained);
    }

    /// On a canonical raw singleton, nominate objects alongside the root
    /// that removes the snapshot. An early queue write does not release its
    /// predecessor: the checkpoint subtracts the actual selected roots.
    pub(crate) fn stage_raw_snapshot_release(
        &mut self,
        record: &SnapshotRecord,
        on_invalid_released_manifest: impl FnOnce(FileSystemError) -> Result<()>,
    ) -> Result<()> {
        if !crate::checkpoint_retirement_enabled(self.store.pool())
            || !snapshot_record_retains_data(record)
            || self.state.snapshots.values().any(|retained| {
                snapshot_record_retains_data(retained) && retained.root == record.root
            })
        {
            return Ok(());
        }
        use crate::types::TransactionManifestObjectRole::{VersionedContent, VersionedContentChunk};
        use crate::{ReclaimObjectKey, ReclaimQueueEntry, ReclaimQueueFamily};

        let current = self.selected_committed_root_summary()?;
        let keyspace = self.object_keyspace();
        let read = |summary: &crate::CommittedRootSummary| {
            let root = crate::root_commit_from_summary(summary);
            let (_, manifest, pages) = crate::recovery::read_pool_authenticated_transaction_manifest(
                self.store.pool(),
                &root,
                self.root_authentication_key,
                keyspace,
            )?;
            Ok::<_, FileSystemError>((manifest, pages))
        };
        let mut protected = std::collections::BTreeSet::new();
        let mut roots = crate::recovery::snapshot_retained_roots(&self.state);
        if !roots.contains(&current) {
            roots.push(current);
        }
        for root in &roots {
            let (manifest, pages) = read(root)?;
            protected.insert(keyspace.transaction_manifest(root.transaction_id));
            protected.extend(pages);
            protected.extend(manifest.entries.into_iter().map(|entry| entry.object_key));
        }
        // A bad surviving root cannot authorize a deletion. Only the walk of
        // the released root is advisory for received deletes. On corrupt input
        // nominate nothing; leave the extent pins for deferred reclaim.
        let (manifest, pages) = match read(&record.root) {
            Ok(released) => released,
            Err(error @ (FileSystemError::CorruptState { .. } | FileSystemError::Decode { .. })) => {
                return on_invalid_released_manifest(error);
            }
            Err(error) => return Err(error),
        };
        let mut queue = self.filesystem.reclaim_queue.lock().unwrap();
        let mut nominate = |key: tidefs_local_object_store::ObjectKey, family| {
            let id = ReclaimObjectKey(*key.as_bytes());
            if !protected.contains(&key) && queue.get(&id).is_none() {
                queue.insert(ReclaimQueueEntry::new(id, -1, family));
            }
        };
        // Include only entries identified by the signed transaction. Dedup
        // targets and mutable refcounts are not candidates; the existing
        // Extent handoff handles redirects before freeing any dependency.
        for entry in manifest.entries {
            let family = match entry.role {
                VersionedContent | VersionedContentChunk => ReclaimQueueFamily::Extent,
                _ => ReclaimQueueFamily::FilesystemMetadata,
            };
            nominate(entry.object_key, family);
        }
        for key in pages.into_iter().chain([keyspace.transaction_manifest(record.root.transaction_id)]) {
            nominate(key, ReclaimQueueFamily::FilesystemMetadata);
        }
        Ok(())
    }

    pub(crate) fn enqueue_released_snapshot_deadlist(
        &mut self,
        record: &SnapshotRecord,
    ) -> Result<()> {
        self.ensure_mutation_allowed("enqueue released snapshot deadlist")?;
        if !snapshot_record_retains_data(record) {
            return Ok(());
        }

        let snapshot_id = snapshot_record_display_name(record);
        if crate::checkpoint_retirement_enabled(self.store.pool()) {
            // The mounted queue was staged with the deleting mutation.
            return self.release_snapshot_extent_pins_after_deadlist_queue(&snapshot_id);
        }
        let deletion_generation = self.state.generation;
        let dataset_uuid = self.mounted_dataset_id();
        let released = DeadlistReleasedRoot::snapshot_or_clone(record.root.clone())?;
        let live_roots = self.deadlist_local_live_roots()?;
        if live_roots.iter().any(|live| live.root == released.root) {
            return self.release_snapshot_extent_pins_after_deadlist_queue(&snapshot_id);
        }
        let input = crate::deadlist::DeadlistDerivationInput::new(released, live_roots);
        let report = self.derive_released_root_deadlist_candidates(input)?;

        if !report.candidates.is_empty() {
            let candidates = report.candidates.iter().map(|candidate| {
                SnapshotDeadObjectCandidate::new(
                    candidate.reclaim_object_key(),
                    dataset_uuid,
                    deletion_generation,
                    deletion_generation,
                )
            });
            self.store
                .pool_mut()
                .raw_primary_store_mut()
                .enqueue_snapshot_deadlist_candidates(candidates)?;
        }

        self.release_snapshot_extent_pins_after_deadlist_queue(&snapshot_id)
    }

    fn release_snapshot_extent_pins_after_deadlist_queue(
        &mut self,
        snapshot_id: &str,
    ) -> Result<()> {
        let store = self.store.pool_mut().raw_primary_store_mut();
        if store.release_snapshot_extent_pins(snapshot_id) > 0 {
            #[cfg(test)]
            crate::persistence::maybe_inject_sync_failure_after_boundary(
                store, crate::FilesystemCommitBoundary::RootCommitSynced,
            )?;
            store.sync_all()?;
        }
        Ok(())
    }

    /// Create a writable clone from a source snapshot.
    ///
    /// The clone shares blocks with the origin snapshot. Writes to the clone
    /// are copy-on-write and do not affect the origin.
    ///
    /// The clone name is validated like a snapshot name.
    pub fn create_clone(
        &mut self,
        clone_name: impl AsRef<str>,
        source_snapshot: impl AsRef<str>,
    ) -> Result<CloneSummary> {
        self.ensure_mutation_allowed("create mounted filesystem clone")?;
        let clone_name = clone_name.as_ref();
        let source_snapshot = source_snapshot.as_ref();

        let clone_name_bytes = snapshot_name_bytes(clone_name)?;
        let source_name_bytes = snapshot_name_bytes(source_snapshot)?;

        if clone_name_bytes == source_name_bytes {
            return Err(FileSystemError::Unsupported {
                operation: "create clone",
                reason: "clone name must differ from source snapshot name",
            });
        }

        self.ensure_snapshot_authority_consistent()?;

        // Verify the source snapshot exists and is protected by the snapshot
        // catalog and typed snapshot authority before sharing its root.
        let source_record = self
            .state
            .snapshots
            .get(&source_name_bytes)
            .cloned()
            .ok_or_else(|| FileSystemError::SnapshotNotFound {
                name: source_snapshot.to_string(),
            })?;
        if !snapshot_record_retains_data(&source_record) {
            return Err(FileSystemError::Unsupported {
                operation: "create clone",
                reason: "clone source must be a data-retaining snapshot or clone",
            });
        }
        self.ensure_snapshot_record_authority(&source_record)?;
        let source = source_record.summary();

        // Ensure no snapshot/clone/bookmark already has this name
        if self.state.snapshots.contains_key(&clone_name_bytes) {
            return Err(FileSystemError::SnapshotAlreadyExists {
                name: clone_name.to_string(),
            });
        }

        self.begin_mutation("create clone")?;
        let created_at_generation = self.bump_generation();

        let record = SnapshotRecord {
            name: clone_name_bytes.clone(),
            root: source.source_root.clone(),
            created_at_generation,
            kind: SnapshotKind::Clone,
            origin: Some(source_name_bytes),
            hold_count: 0,
            hold_tag: None,
        };

        let summary = record.summary();
        let clone_summary = CloneSummary {
            name: clone_name.to_string(),
            origin: source_snapshot.to_string(),
            source_transaction_id: summary.source_transaction_id,
            source_generation: summary.source_generation,
            created_at_generation: summary.created_at_generation,
        };
        self.state
            .snapshots
            .insert(clone_name_bytes, record.clone());
        let source_dataset_path = self.mounted_dataset_path().to_string();
        let source_dataset_id = DatasetId::from_bytes(self.mounted_dataset_id());
        let authority_transition = self
            .dataset_catalog_mut()
            .and_then(|catalog| {
                reconcile_snapshot_record_catalog_entry(
                    catalog,
                    &record,
                    &source_dataset_path,
                    source_dataset_id,
                )
            });
        if let Err(error) = authority_transition {
            self.rollback_mutation_delta();
            return Err(error);
        }
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        let summary_snapshot = summary.clone();
        // A clone owns a typed snapshot root and catalog entry.  Do not let
        // deferred mounted commit batching acknowledge that authority before
        // the canonical Pool composition contains it.
        self.force_commit(summary_snapshot)?;
        Ok(clone_summary)
    }

    /// Delete a clone. This also removes the underlying snapshot data.
    ///
    /// Clone records are separate entries in the current local snapshot table.
    /// This path removes the named clone entry without modifying its origin
    /// entry.
    pub(crate) fn delete_clone_without_deadlist(
        &mut self,
        name: impl AsRef<str>,
        on_invalid_released_manifest: impl FnOnce(FileSystemError) -> Result<()>,
    ) -> Result<(SnapshotSummary, SnapshotRecord)> {
        self.ensure_mutation_allowed("delete mounted filesystem clone")?;
        let name = name.as_ref();
        let name_bytes = snapshot_name_bytes(name)?;
        let record = self
            .state
            .snapshots
            .get(&name_bytes)
            .cloned()
            .ok_or_else(|| FileSystemError::SnapshotNotFound {
                name: name.to_string(),
            })?;

        if record.kind != SnapshotKind::Clone {
            return Err(FileSystemError::NotAClone {
                name: name.to_string(),
            });
        }

        if record.hold_count > 0 {
            return Err(FileSystemError::SnapshotHeld {
                name: name.to_string(),
                hold_count: record.hold_count,
                hold_tag: record.hold_tag.clone(),
            });
        }

        self.ensure_snapshot_authority_consistent()?;
        let protect_snapshot_append = self.store.can_protect_ordinary_root()
            && crate::checkpoint_retirement_enabled(self.store.pool())
            && self.mounted_mutation_quiescence_failure().is_none();

        self.begin_mutation("delete clone")?;
        self.bump_generation();
        self.state.snapshots.remove(&name_bytes);
        let source_dataset_path = self.mounted_dataset_path().to_string();
        let authority_transition = self.dataset_catalog_mut().and_then(|catalog| {
            remove_snapshot_record_catalog_entry(catalog, &record, &source_dataset_path)
        });
        if let Err(error) = authority_transition {
            self.rollback_mutation_delta();
            return Err(error);
        }
        if let Err(error) = self.stage_raw_snapshot_release(&record, on_invalid_released_manifest) {
            self.rollback_mutation_delta();
            return Err(error);
        }
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        // Select catalog removal before reclaim uses the nominated objects.
        let summary = self.force_commit_with_snapshot_admission(record.summary(), protect_snapshot_append)?;
        self.forget_released_snapshot_allocation(&record);
        Ok((summary, record))
    }

    pub fn delete_clone(&mut self, name: impl AsRef<str>) -> Result<SnapshotSummary> {
        self.ensure_mutation_allowed("delete mounted filesystem clone")?;
        let (summary, record) = self.delete_clone_without_deadlist(name, Err)?;
        self.enqueue_released_snapshot_deadlist(&record)?;
        Ok(summary)
    }

    /// Promote a clone to an independent snapshot, severing the origin link.
    ///
    /// After promotion, the clone becomes a regular snapshot. Its data remains
    /// on disk (or in the object store) independent of the origin.
    /// The origin snapshot can be deleted safely after promotion.
    pub fn promote_clone(&mut self, name: impl AsRef<str>) -> Result<PromoteReport> {
        self.ensure_mutation_allowed("promote mounted filesystem clone")?;
        let name = name.as_ref();
        let name_bytes = snapshot_name_bytes(name)?;
        let record = self
            .state
            .snapshots
            .get(&name_bytes)
            .cloned()
            .ok_or_else(|| FileSystemError::SnapshotNotFound {
                name: name.to_string(),
            })?;

        if record.kind != SnapshotKind::Clone {
            return Err(FileSystemError::NotAClone {
                name: name.to_string(),
            });
        }

        let origin_name = record
            .origin
            .clone()
            .ok_or(FileSystemError::CloneOriginRequired {
                operation: "promote clone",
            })?;

        let origin_str = String::from_utf8_lossy(&origin_name).into_owned();
        self.ensure_snapshot_authority_consistent()?;
        let origin_record = self.state.snapshots.get(&origin_name).cloned().ok_or(
            FileSystemError::CorruptState {
                reason: "clone promotion origin snapshot is missing",
            },
        )?;
        if !snapshot_record_retains_data(&origin_record) {
            return Err(FileSystemError::CorruptState {
                reason: "clone promotion origin is not data-retaining",
            });
        }
        self.ensure_snapshot_record_authority(&record)?;
        self.ensure_snapshot_record_authority(&origin_record)?;

        self.begin_mutation("promote clone")?;
        let generation = self.bump_generation();

        let promoted = SnapshotRecord {
            name: record.name.clone(),
            root: record.root,
            created_at_generation: record.created_at_generation,
            kind: SnapshotKind::Snapshot,
            origin: None,
            hold_count: record.hold_count,
            hold_tag: record.hold_tag.clone(),
        };

        self.state.snapshots.insert(name_bytes, promoted.clone());
        let source_dataset_path = self.mounted_dataset_path().to_string();
        let source_dataset_id = DatasetId::from_bytes(self.mounted_dataset_id());
        reconcile_snapshot_record_catalog_entry(
            self.dataset_catalog_mut()?,
            &promoted,
            &source_dataset_path,
            source_dataset_id,
        )?;
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        // Promotion changes the typed snapshot object's kind and its catalog
        // flags.  It is one canonical authority transition and therefore must
        // not remain deferred behind mounted I/O batching.
        self.force_commit(())?;
        Ok(PromoteReport {
            name: name.to_string(),
            previous_origin: origin_str,
            generation,
        })
    }

    #[cfg(feature = "replication-io")]
    fn finish_received_snapshot_deletion(
        &mut self,
        summary: SnapshotSummary,
        record: &SnapshotRecord,
        mutation: &SnapshotMutation,
        deferred: Option<FileSystemError>,
    ) -> SnapshotMutationApplyReport {
        let result = match deferred {
            Some(error) => Err(error),
            None => self.enqueue_released_snapshot_deadlist(record),
        };
        match result {
            Ok(()) => SnapshotMutationApplyReport::Deleted(summary),
            Err(err) => SnapshotMutationApplyReport::DeletedWithDeferredDeadlist {
                summary,
                deadlist: SnapshotDeletionDeadlistDeferral {
                    name: snapshot_record_display_name(record),
                    root_id: mutation.root_id,
                    kind: record.kind,
                    source_transaction_id: record.root.transaction_id,
                    source_generation: record.root.generation,
                    reason: err.to_string(),
                },
            },
        }
    }

    /// Apply a VFSSEND2 snapshot-record mutation through the local lifecycle.
    #[cfg(feature = "replication-io")]
    pub fn apply_vfssend2_snapshot_mutation(
        &mut self,
        mutation: &SnapshotMutation,
    ) -> Result<SnapshotMutationApplyReport> {
        self.ensure_mutation_allowed("apply VFSSEND2 snapshot mutation")?;
        match mutation.kind {
            SnapshotMutationKind::Promote => {
                let (name, record) =
                    self.vfssend2_mutation_target(mutation, "clone promotion", "clone root")?;
                if record.kind != SnapshotKind::Clone {
                    return Err(FileSystemError::NotAClone { name });
                }
                self.promote_clone(&name)
                    .map(SnapshotMutationApplyReport::Promoted)
            }
            SnapshotMutationKind::Delete => {
                let (name, record) = self.vfssend2_mutation_target(
                    mutation,
                    "snapshot-record deletion",
                    "snapshot root",
                )?;
                let mut deferred = None;
                let defer_invalid = |error| {
                    deferred = Some(error);
                    Ok(())
                };
                let result = match record.kind {
                    SnapshotKind::Snapshot => self.delete_snapshot_without_deadlist(&name, defer_invalid),
                    SnapshotKind::Clone => self.delete_clone_without_deadlist(&name, defer_invalid),
                    SnapshotKind::Bookmark => {
                        return Err(FileSystemError::Unsupported {
                            operation: "apply VFSSEND2 snapshot deletion",
                            reason: "bookmarks do not retain snapshot data",
                        });
                    }
                };
                match result {
                    Ok((summary, deleted_record)) => Ok(self.finish_received_snapshot_deletion(
                        summary,
                        &deleted_record,
                        mutation,
                        deferred,
                    )),
                    Err(FileSystemError::SnapshotHeld {
                        name,
                        hold_count,
                        hold_tag,
                    }) => Ok(SnapshotMutationApplyReport::DeleteDeferred(
                        SnapshotDeletionDeferral {
                            name,
                            root_id: mutation.root_id,
                            kind: record.kind,
                            hold_count,
                            hold_tag,
                        },
                    )),
                    Err(err) => Err(err),
                }
            }
        }
    }

    #[cfg(feature = "replication-io")]
    fn vfssend2_mutation_target(
        &self,
        mutation: &SnapshotMutation,
        operation: &'static str,
        root_label: &'static str,
    ) -> Result<(String, SnapshotRecord)> {
        let name = String::from_utf8(mutation.snapshot_name.clone()).map_err(|_| {
            FileSystemError::InvalidName {
                name: mutation.snapshot_name.clone(),
                reason: "VFSSEND2 snapshot mutation name must be UTF-8",
            }
        })?;
        let name_bytes = snapshot_name_bytes(&name)?;
        let record = self
            .state
            .snapshots
            .get(&name_bytes)
            .cloned()
            .ok_or_else(|| FileSystemError::LifecycleError {
                reason: format!(
                    "VFSSEND2 {operation} references unknown {root_label} {} for '{name}'",
                    snapshot_root_id_hex(&mutation.root_id)
                ),
            })?;
        let local_root_id = snapshot_record_root_id(&record);
        if local_root_id != mutation.root_id {
            return Err(FileSystemError::LifecycleError {
                reason: format!(
                    "VFSSEND2 {operation} references unknown {root_label} {} for '{name}' (local root is {})",
                    snapshot_root_id_hex(&mutation.root_id),
                    snapshot_root_id_hex(&local_root_id)
                ),
            });
        }
        Ok((name, record))
    }

    /// List all clones in the snapshot catalog.
    pub fn list_clones(&self) -> Vec<CloneSummary> {
        self.state
            .snapshots
            .values()
            .filter(|r| r.kind == SnapshotKind::Clone)
            .map(|r| {
                let origin = r
                    .origin
                    .as_ref()
                    .map(|o| String::from_utf8_lossy(o).into_owned())
                    .unwrap_or_default();
                CloneSummary {
                    name: String::from_utf8_lossy(&r.name).into_owned(),
                    origin,
                    source_transaction_id: r.root.transaction_id,
                    source_generation: r.root.generation,
                    created_at_generation: r.created_at_generation,
                }
            })
            .collect()
    }

    /// Return the origin snapshot name for a clone, if it is one.
    pub fn clone_origin(&self, name: impl AsRef<str>) -> Result<Option<String>> {
        let name_bytes = snapshot_name_bytes(name.as_ref())?;
        let record = self.state.snapshots.get(&name_bytes).ok_or_else(|| {
            FileSystemError::SnapshotNotFound {
                name: name.as_ref().to_string(),
            }
        })?;

        if record.kind != SnapshotKind::Clone {
            return Ok(None);
        }

        Ok(record
            .origin
            .as_ref()
            .map(|o| String::from_utf8_lossy(o).into_owned()))
    }
}

// ---------------------------------------------------------------------------
// Bookmark operations
// ---------------------------------------------------------------------------

/// Identity of a catalog entry used as the source or target of a bookmark edit.
/// Holds are deliberately not part of the identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BookmarkEntryIdentity {
    snapshot: SnapshotSummary,
    kind: SnapshotKind,
    origin: Option<Vec<u8>>,
}

impl BookmarkEntryIdentity {
    fn from_record(record: &SnapshotRecord) -> Self {
        Self {
            snapshot: record.summary(),
            kind: record.kind,
            origin: record.origin.clone(),
        }
    }
}

impl LocalFileSystem {
    /// Validate bookmark creation on the selected root without opening a writer.
    pub fn check_bookmark_create(&self, bookmark: &str, source: &str) -> Result<BookmarkEntryIdentity> {
        self.bookmark_create_input(bookmark, source)
            .map(|(_, _, record)| BookmarkEntryIdentity::from_record(record))
    }

    fn bookmark_create_input(
        &self,
        bookmark: &str,
        source: &str,
    ) -> Result<(Vec<u8>, Vec<u8>, &SnapshotRecord)> {
        let bookmark_bytes = snapshot_name_bytes(bookmark)?;
        let source_bytes = snapshot_name_bytes(source)?;
        let record = self.state.snapshots.get(&source_bytes).ok_or_else(|| {
            FileSystemError::SnapshotNotFound { name: source.to_string() }
        })?;
        if self.state.snapshots.contains_key(&bookmark_bytes) {
            return Err(FileSystemError::SnapshotAlreadyExists {
                name: bookmark.to_string(),
            });
        }
        Ok((bookmark_bytes, source_bytes, record))
    }

    /// Create a lightweight bookmark that references a snapshot without
    /// retaining data blocks.
    ///
    /// Bookmarks serve as anchors for incremental replication. They can be
    /// created and deleted without affecting snapshot data retention.
    pub fn create_bookmark(
        &mut self,
        bookmark_name: impl AsRef<str>,
        source_snapshot: impl AsRef<str>,
    ) -> Result<BookmarkSummary> {
        self.ensure_mutation_allowed("create mounted filesystem bookmark")?;
        let bookmark_name = bookmark_name.as_ref();
        let source_snapshot = source_snapshot.as_ref();

        let (bookmark_bytes, source_bytes, source) =
            self.bookmark_create_input(bookmark_name, source_snapshot)?;
        let root = source.root.clone();

        self.begin_mutation("create bookmark")?;
        let created_at_generation = self.bump_generation();

        let record = SnapshotRecord {
            name: bookmark_bytes.clone(),
            root,
            created_at_generation,
            kind: SnapshotKind::Bookmark,
            origin: Some(source_bytes),
            hold_count: 0,
            hold_tag: None,
        };

        let summary = record.summary();
        let bookmark_summary = BookmarkSummary {
            name: bookmark_name.to_string(),
            source_snapshot: source_snapshot.to_string(),
            source_transaction_id: summary.source_transaction_id,
            source_generation: summary.source_generation,
            created_at_generation: summary.created_at_generation,
        };
        self.state.snapshots.insert(bookmark_bytes, record);
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        // Acknowledge the catalog edit only after publication, even on a
        // mount that batches ordinary writes.
        self.force_commit(bookmark_summary)
    }

    /// Validate bookmark deletion on the selected root without opening a writer.
    pub fn check_bookmark_delete(&self, name: &str) -> Result<BookmarkEntryIdentity> {
        self.bookmark_delete_input(name)
            .map(|(_, record)| BookmarkEntryIdentity::from_record(record))
    }

    fn bookmark_delete_input(&self, name: &str) -> Result<(Vec<u8>, &SnapshotRecord)> {
        let name_bytes = snapshot_name_bytes(name)?;
        let record = self
            .state
            .snapshots
            .get(&name_bytes)
            .filter(|record| record.kind == SnapshotKind::Bookmark)
            .ok_or_else(|| FileSystemError::BookmarkNotFound {
                name: name.to_string(),
            })?;
        Ok((name_bytes, record))
    }

    /// Delete a bookmark.
    pub fn delete_bookmark(&mut self, name: impl AsRef<str>) -> Result<SnapshotSummary> {
        self.ensure_mutation_allowed("delete mounted filesystem bookmark")?;
        let (name_bytes, record) = self.bookmark_delete_input(name.as_ref())?;
        let summary = record.summary();
        self.begin_mutation("delete bookmark")?;
        self.bump_generation();
        self.state.snapshots.remove(&name_bytes);
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        self.force_commit(summary)
    }

    /// List all bookmarks in the snapshot catalog.
    pub fn list_bookmarks(&self) -> Vec<BookmarkSummary> {
        self.state
            .snapshots
            .values()
            .filter(|r| r.kind == SnapshotKind::Bookmark)
            .map(|r| {
                let source = r
                    .origin
                    .as_ref()
                    .map(|o| String::from_utf8_lossy(o).into_owned())
                    .unwrap_or_default();
                BookmarkSummary {
                    name: String::from_utf8_lossy(&r.name).into_owned(),
                    source_snapshot: source,
                    source_transaction_id: r.root.transaction_id,
                    source_generation: r.root.generation,
                    created_at_generation: r.created_at_generation,
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Hold operations
// ---------------------------------------------------------------------------

/// A change to a snapshot or clone's reference-counted hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotHoldChange {
    Hold,
    Release,
}

impl LocalFileSystem {
    /// Validate a hold change on the selected root without starting a mutation.
    pub fn check_snapshot_hold_change(&self, name: &str, change: SnapshotHoldChange) -> Result<()> {
        self.snapshot_hold_change(name, change).map(|_| ())
    }

    fn snapshot_hold_change(
        &self,
        name: &str,
        change: SnapshotHoldChange,
    ) -> Result<(Vec<u8>, &SnapshotRecord, u32)> {
        let name_bytes = snapshot_name_bytes(name)?;
        let record = self.state.snapshots.get(&name_bytes).ok_or_else(|| {
            FileSystemError::SnapshotNotFound { name: name.to_string() }
        })?;
        if record.kind == SnapshotKind::Bookmark {
            return Err(FileSystemError::HoldOnBookmark { name: name.to_string() });
        }
        let count = match change {
            SnapshotHoldChange::Hold => record.hold_count.checked_add(1).ok_or(
                FileSystemError::Unsupported {
                    operation: "hold snapshot",
                    reason: "maximum active hold count reached",
                },
            )?,
            SnapshotHoldChange::Release => record.hold_count.checked_sub(1).ok_or(
                FileSystemError::Unsupported {
                    operation: "release hold",
                    reason: "no active holds to release",
                },
            )?,
        };
        Ok((name_bytes, record, count))
    }

    /// Place a temporary hold on a snapshot or clone, preventing its deletion.
    ///
    /// Holds are reference-counted. Each `hold_snapshot` call increments the
    /// count; `release_snapshot` decrements it. A snapshot cannot be deleted
    /// while `hold_count > 0`.
    ///
    /// Bookmarks cannot be held — they are already lightweight.
    /// Place a hold with an optional descriptive tag.
    ///
    /// When `tag` is None, this is a general-purpose hold.
    /// When `tag` is Some, the tag identifies the holding session
    /// (e.g. "export") for diagnostics and crash recovery.
    pub fn hold_snapshot_tagged(
        &mut self,
        name: impl AsRef<str>,
        tag: Option<&str>,
    ) -> Result<HoldInfo> {
        self.ensure_mutation_allowed("hold mounted filesystem snapshot")?;
        let name = name.as_ref();
        let (name_bytes, record, count) = self.snapshot_hold_change(name, SnapshotHoldChange::Hold)?;
        let mut updated = record.clone();
        updated.hold_count = count;
        self.begin_mutation("hold snapshot")?;
        self.bump_generation();
        if tag.is_some() {
            updated.hold_tag = tag.map(|t| t.to_string());
        }
        let info = HoldInfo {
            snapshot_name: name.to_string(),
            hold_count: updated.hold_count,
            kind: updated.kind,
            hold_tag: updated.hold_tag.clone(),
        };

        self.state.snapshots.insert(name_bytes, updated);
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        // An acknowledged protection must survive owner loss even when
        // ordinary mounted writes use deferred commit batching.
        self.force_commit(info)
    }

    /// Place a general-purpose hold (no tag).
    pub fn hold_snapshot(&mut self, name: impl AsRef<str>) -> Result<HoldInfo> {
        self.ensure_mutation_allowed("hold mounted filesystem snapshot")?;
        self.hold_snapshot_tagged(name, None)
    }

    /// Validate the retained root before a live operator changes its hold count.
    pub(crate) fn change_live_snapshot_hold(&mut self, name: &str, change: SnapshotHoldChange) -> Result<HoldInfo> {
        self.ensure_mutation_allowed(match change {
            SnapshotHoldChange::Hold => "hold mounted filesystem snapshot",
            SnapshotHoldChange::Release => "release mounted filesystem snapshot hold",
        })?;
        let (_, record, _) = self.snapshot_hold_change(name, change)?;
        check_retained_snapshot_authority(
            self.pool_runtime(), record, self.mounted_dataset_path(),
            DatasetId::from_bytes(self.mounted_dataset_id()),
        )?;
        match change {
            SnapshotHoldChange::Hold => self.hold_snapshot(name),
            SnapshotHoldChange::Release => self.release_snapshot(name),
        }
    }

    /// Release a previously placed hold.
    ///
    /// When hold_count reaches 0 (and no other active holds exist), the
    /// snapshot or clone can be deleted.
    pub fn release_snapshot(&mut self, name: impl AsRef<str>) -> Result<HoldInfo> {
        self.ensure_mutation_allowed("release mounted filesystem snapshot hold")?;
        let name = name.as_ref();
        let (name_bytes, record, count) = self.snapshot_hold_change(name, SnapshotHoldChange::Release)?;
        let mut updated = record.clone();

        self.begin_mutation("release snapshot hold")?;
        self.bump_generation();

        updated.hold_count = count;
        // Clear the tag when all holds are released
        if updated.hold_count == 0 {
            updated.hold_tag = None;
        }
        let info = HoldInfo {
            snapshot_name: name.to_string(),
            hold_count: updated.hold_count,
            kind: updated.kind,
            hold_tag: updated.hold_tag.clone(),
        };

        self.state.snapshots.insert(name_bytes, updated);
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        self.force_commit(info)
    }

    /// Query hold state for a snapshot or clone.
    pub fn hold_info(&self, name: impl AsRef<str>) -> Result<HoldInfo> {
        Ok(snapshot_hold_info(self.snapshot_record_for_hold(name.as_ref())?))
    }

    /// List all held snapshots and clones.
    pub fn list_holds(&self) -> Vec<HoldInfo> {
        self.state
            .snapshots
            .values()
            .filter(|r| r.hold_count > 0)
            .map(snapshot_hold_info)
            .collect()
    }

    /// Validate every selected hold row before returning any from a live owner.
    pub(crate) fn checked_live_snapshot_holds(&self, name: Option<&str>, secondary: &[[u8; 16]]) -> Result<Vec<HoldInfo>> {
        let runtime = self.pool_runtime();
        let checked = |engine: &crate::FilesystemDatasetEngine, record: &SnapshotRecord| {
            let source = &engine.mounted_dataset_path;
            let dataset_id = DatasetId::from_bytes(engine.mounted_dataset_id);
            check_retained_snapshot_authority(runtime, record, source, dataset_id)?;
            Ok(snapshot_hold_info(record))
        };
        if let Some(name) = name {
            return checked(&self.filesystem, self.snapshot_record_for_hold(name)?).map(|row| vec![row]);
        }
        let mut holds = Vec::new();
        let mut append = |engine: &crate::FilesystemDatasetEngine| -> Result<()> {
            let path = &engine.mounted_dataset_path;
            for record in engine.state.snapshots.values().filter(|record| record.hold_count > 0) {
                let mut row = checked(engine, record)?;
                if path != "root" {
                    row.snapshot_name = snapshot_record_catalog_name_for_dataset(record, path);
                }
                holds.push(row);
            }
            Ok(())
        };
        append(&self.filesystem)?;
        for id in secondary {
            if *id == self.mounted_dataset_id() {
                // A managed primary may also appear in the mount registry.
                continue;
            }
            let engine = self.parked_filesystems.get(id).ok_or(FileSystemError::CorruptState {
                reason: "mounted filesystem is missing from the Pool owner",
            })?;
            append(engine)?;
        }
        Ok(holds)
    }

    fn snapshot_record_for_hold(&self, name: &str) -> Result<&SnapshotRecord> {
        self.state.snapshots.get(&snapshot_name_bytes(name)?).ok_or_else(|| {
            FileSystemError::SnapshotNotFound { name: name.to_string() }
        })
    }

    /// Guard deletion: returns Ok(()) if the snapshot/clone can be deleted,
    /// Err(SnapshotHeld) if holds are active.
    pub fn check_deletable(&self, name: impl AsRef<str>) -> Result<()> {
        let name_bytes = snapshot_name_bytes(name.as_ref())?;
        let record = self.state.snapshots.get(&name_bytes).ok_or_else(|| {
            FileSystemError::SnapshotNotFound {
                name: name.as_ref().to_string(),
            }
        })?;

        if record.hold_count > 0 {
            return Err(FileSystemError::SnapshotHeld {
                name: name.as_ref().to_string(),
                hold_count: record.hold_count,
                hold_tag: record.hold_tag.clone(),
            });
        }
        Ok(())
    }
}

fn snapshot_hold_info(record: &SnapshotRecord) -> HoldInfo {
    HoldInfo {
        snapshot_name: snapshot_record_display_name(record),
        hold_count: record.hold_count,
        kind: record.kind,
        hold_tag: record.hold_tag.clone(),
    }
}

// ---------------------------------------------------------------------------
// Extended snapshot listing (includes kind in summary)
// ---------------------------------------------------------------------------

/// Extended snapshot descriptor that includes kind and origin information.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotDescriptor {
    pub name: String,
    pub kind: SnapshotKind,
    pub origin: Option<String>,
    pub hold_count: u32,
    pub source_transaction_id: u64,
    pub source_generation: u64,
    pub created_at_generation: u64,
}

/// Machine representation of a local volume snapshot.
pub fn volume_snapshot_json(summary: &tidefs_pool_runtime::VolumeSnapshotSummary) -> serde_json::Value {
    serde_json::json!({
        "path": summary.path,
        "id": summary.snapshot_id.to_string(),
        "source": summary.source_path,
        "source_id": summary.source_dataset_id.to_string(),
        "source_kind": "volume",
        "source_generation": summary.source_generation,
        "snapshot_generation": summary.snapshot_generation,
        "size": summary.geometry.capacity_bytes,
        "block_size": summary.geometry.block_size_bytes,
    })
}

/// Render a checked ordinary snapshot inventory without changing row order.
pub fn snapshot_inventory_json(
    pool_name: &str,
    pool_uuid: [u8; 16],
    snapshots: &[SnapshotDescriptor],
    volumes: &[tidefs_pool_runtime::VolumeSnapshotSummary],
) -> serde_json::Value {
    let snapshots: Vec<_> = snapshots
        .iter()
        .map(|entry| serde_json::json!({
            "name": entry.name,
            "kind": entry.kind.label(),
            "origin": entry.origin,
            "hold_count": entry.hold_count,
            "source_transaction_id": entry.source_transaction_id,
            "source_generation": entry.source_generation,
            "created_at_generation": entry.created_at_generation,
        }))
        .collect();
    let volume_snapshots: Vec<_> = volumes.iter().map(volume_snapshot_json).collect();
    serde_json::json!({
        "pool_name": pool_name,
        "pool_uuid": crate::vfs_engine_impl::live_admin_hex_encode(&pool_uuid),
        "snapshots": snapshots,
        "volume_snapshots": volume_snapshots,
    })
}

fn ensure_snapshot_authority_consistent(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    state: &crate::FileSystemState,
    source_dataset_path: &str,
    source_dataset_id: DatasetId,
) -> Result<()> {
    let expected = checked_snapshot_catalog_names(runtime, state, source_dataset_path, source_dataset_id)?;
    ensure_no_orphan_snapshot_entries(runtime, |id| (id == source_dataset_id).then_some(expected.as_slice()))
}

fn checked_snapshot_catalog_names(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    state: &crate::FileSystemState,
    source_dataset_path: &str,
    source_dataset_id: DatasetId,
) -> Result<Vec<String>> {
    let mut expected_catalog_names = Vec::new();

    for record in state.snapshots.values() {
        if !snapshot_record_retains_data(record) {
            continue;
        }

        check_retained_snapshot_authority(runtime, record, source_dataset_path, source_dataset_id)?;

        expected_catalog_names.push(snapshot_record_catalog_name_for_dataset(
            record,
            source_dataset_path,
        ));
    }

    expected_catalog_names.sort();
    Ok(expected_catalog_names)
}

fn check_retained_snapshot_authority(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    record: &SnapshotRecord,
    source: &str,
    dataset_id: DatasetId,
) -> Result<()> {
    if !snapshot_record_retains_data(record) {
        return Ok(());
    }
    if !snapshot_catalog_entry_matches(runtime.dataset_catalog(), record, source, dataset_id) {
        return Err(FileSystemError::CorruptState {
            reason: "snapshot authority catalog entry does not match snapshot state",
        });
    }
    ensure_snapshot_record_typed_root(runtime, record, dataset_id)
}

fn ensure_no_orphan_snapshot_entries<'a>(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    expected_for: impl Fn(DatasetId) -> Option<&'a [String]>,
) -> Result<()> {
    let catalog = runtime.dataset_catalog();
    for (entry_name, _dataset_id, dataset_type, _txg, _flags, _state) in catalog.list_all() {
        if dataset_type != DatasetType::Snapshot {
            continue;
        }
        let parent = catalog.lineage_parent(&entry_name)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "snapshot authority lineage could not be inspected",
            })?;
        if parent.and_then(&expected_for).is_some_and(|expected| expected.binary_search(&entry_name).is_err()) {
            return Err(FileSystemError::CorruptState {
                reason: "snapshot authority catalog contains an orphan snapshot entry",
            });
        }
    }

    Ok(())
}

fn ensure_snapshot_record_typed_root(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    record: &SnapshotRecord,
    source_dataset_id: DatasetId,
) -> Result<()> {
    let expected = snapshot_record_typed_root_for_dataset(record, source_dataset_id)?;
    let stored = runtime.load_snapshot_root(snapshot_record_dataset_id_for_dataset(
        record,
        source_dataset_id,
    ))?;
    if stored != expected {
        return Err(FileSystemError::CorruptState {
            reason: "snapshot authority typed root does not match snapshot record",
        });
    }
    let source_bytes = runtime.load_root_reference(stored.source_reference)?;
    if tidefs_pool_runtime::PoolRuntime::dataset_root_reference(
        stored.source_reference.dataset_id,
        stored.source_reference.kind,
        stored.source_reference.semantic_generation,
        &source_bytes,
    ) != stored.source_reference
    {
        return Err(FileSystemError::CorruptState {
            reason: "snapshot authority source object does not match its exact reference",
        });
    }
    Ok(())
}

fn authenticated_offline_snapshot_state(
    runtime: &mut tidefs_pool_runtime::PoolRuntime,
    path: &str,
    key: crate::RootAuthenticationKey,
) -> Result<crate::FileSystemState> {
    if !runtime.pool().is_read_only() {
        return Err(FileSystemError::CorruptState {
            reason: "offline snapshot inspection requires a read-only Pool",
        });
    }
    let catalog = runtime.dataset_catalog();
    let id = catalog.mount_lookup(path).map_err(tidefs_pool_runtime::PoolRuntimeError::from)?;
    if catalog.dataset_type(path).ok() != Some(DatasetType::Filesystem)
        || catalog.lifecycle_state(path).map(|state| state.to_u8()).ok() != Some(0)
    {
        return Err(FileSystemError::CorruptState {
            reason: "snapshot inventory requires an active filesystem",
        });
    }
    let (state, _, _) = crate::recovery::recover_canonical_committed_state_for_dataset_admitting_pending_replicated_repair(
        runtime, id, key, crate::RecoveryPolicy::ReadOnly,
    )?;
    ensure_snapshot_authority_consistent(runtime, &state, path, id)?;
    Ok(state)
}

fn snapshot_descriptor(record: &SnapshotRecord) -> SnapshotDescriptor {
    SnapshotDescriptor {
        name: snapshot_record_display_name(record),
        kind: record.kind,
        origin: record
            .origin
            .as_ref()
            .map(|origin| String::from_utf8_lossy(origin).into_owned()),
        hold_count: record.hold_count,
        source_transaction_id: record.root.transaction_id,
        source_generation: record.root.generation,
        created_at_generation: record.created_at_generation,
    }
}

impl LocalFileSystem {
    /// List all snapshot catalog entries with kind, origin, and hold metadata.
    pub fn list_snapshots_extended(&self) -> Vec<SnapshotDescriptor> {
        self.state
            .snapshots
            .values()
            .map(snapshot_descriptor)
            .collect()
    }

    /// Read a named filesystem's inventory from the selected, authenticated
    /// root of a retained read-only Pool, without attaching a mounted engine.
    pub fn inspect_named_filesystem_snapshots(
        runtime: &mut tidefs_pool_runtime::PoolRuntime,
        path: &str,
        key: crate::RootAuthenticationKey,
    ) -> Result<Vec<SnapshotDescriptor>> {
        let state = authenticated_offline_snapshot_state(runtime, path, key)?;
        Ok(state
            .snapshots
            .values()
            .map(|record| {
                let mut row = snapshot_descriptor(record);
                row.name = snapshot_record_catalog_name_for_dataset(record, path);
                row.origin = row.origin.map(|origin| format!("{path}@{origin}"));
                row
            })
            .collect())
    }

    /// Read held entries without attaching the filesystem or changing the Pool.
    pub fn inspect_named_filesystem_holds(
        runtime: &mut tidefs_pool_runtime::PoolRuntime,
        path: &str,
        key: crate::RootAuthenticationKey,
    ) -> Result<Vec<HoldInfo>> {
        let state = authenticated_offline_snapshot_state(runtime, path, key)?;
        Ok(state.snapshots.values().filter(|record| record.hold_count > 0).map(|record| {
            let mut row = snapshot_hold_info(record);
            row.snapshot_name = snapshot_record_catalog_name_for_dataset(record, path);
            row
        }).collect())
    }

    /// Read one exact entry from the authenticated filesystem, even if it is
    /// not held. A bookmark can have a zero count but cannot retain data.
    pub fn inspect_named_filesystem_hold(
        runtime: &mut tidefs_pool_runtime::PoolRuntime,
        path: &str,
        name: &str,
        key: crate::RootAuthenticationKey,
    ) -> Result<HoldInfo> {
        let state = authenticated_offline_snapshot_state(runtime, path, key)?;
        let record = state.snapshots.get(&snapshot_name_bytes(name)?)
            .ok_or_else(|| FileSystemError::SnapshotNotFound { name: name.to_string() })?;
        let mut row = snapshot_hold_info(record);
        row.snapshot_name = snapshot_record_catalog_name_for_dataset(record, path);
        Ok(row)
    }

    /// List snapshot metadata only after validating the Pool catalog and
    /// typed root references that retain each snapshot.
    pub fn list_snapshots_extended_checked(&self) -> Result<Vec<SnapshotDescriptor>> {
        self.ensure_snapshot_authority_consistent()?;
        Ok(self.list_snapshots_extended())
    }

    /// Prune regular snapshots according to a local retention policy.
    ///
    /// Retention applies only to `SnapshotKind::Snapshot` records. Clones and
    /// bookmarks are excluded from policy selection, and held snapshots are
    /// reported without being deleted.
    pub fn prune_snapshots(
        &mut self,
        policy: SnapshotRetentionPolicy,
    ) -> Result<SnapshotRetentionReport> {
        self.ensure_mutation_allowed("prune mounted filesystem snapshots")?;
        let (names, report) = self.plan_snapshot_prune(policy);
        // Deletions check authority before publishing. Without a deletion,
        // check it here before reporting retained snapshots as valid.
        if names.is_empty() {
            self.ensure_snapshot_authority_consistent()?;
        } else if !crate::checkpoint_retirement_enabled(self.store.pool()) {
            // These carriers derive reclaim after selection. Refuse an unreadable
            // later target before publishing any part of the pruning plan.
            for name in &names {
                let (_, record) = self.snapshot_for_deletion(name)?;
                self.ensure_snapshot_record_authority(record)?;
                self.check_snapshot_manifest(record)?;
            }
            self.check_mirror_prune_retained_manifests()?;
        }
        self.apply_snapshot_prune(names, report)
    }

    /// Keep a single undo record and one durable publication per bounded group
    /// on the local raw mounted path. Other carriers keep per-snapshot commits.
    pub(crate) fn prune_mounted_snapshots(
        &mut self,
        policy: SnapshotRetentionPolicy,
    ) -> Result<SnapshotRetentionReport> {
        const GROUP_SIZE: usize = 8;

        self.ensure_mutation_allowed("prune mounted filesystem snapshots")?;
        if !self.store.can_protect_ordinary_root()
            || !crate::checkpoint_retirement_enabled(self.store.pool())
            || self.mounted_mutation_quiescence_failure().is_some()
        {
            return self.prune_snapshots(policy);
        }
        let (names, mut report) = self.plan_snapshot_prune(policy);
        if names.len() < 2 {
            if names.is_empty() {
                self.ensure_snapshot_authority_consistent()?;
            }
            return self.apply_snapshot_prune(names, report);
        }
        for names in names.chunks(GROUP_SIZE) {
            if let Err(source) = self.commit_snapshot_prune_group(names, &mut report.pruned_snapshots) {
                return Err(FileSystemError::SnapshotPruneGroupInterrupted {
                    completed: report.pruned_snapshots.into_iter().map(|snapshot| snapshot.name).collect(),
                    first: names[0].clone(),
                    last: names[names.len() - 1].clone(),
                    source: Box::new(source),
                });
            }
        }
        Ok(self.finish_snapshot_prune_report(report))
    }

    fn commit_snapshot_prune_group(
        &mut self,
        names: &[String],
        completed: &mut Vec<SnapshotSummary>,
    ) -> Result<()> {
        self.ensure_snapshot_authority_consistent()?;
        self.begin_mutation("prune snapshot group")?;
        let staged = names.iter().map(|name| {
            let (key, record) = self.snapshot_for_deletion(name)?;
            let record = record.clone();
            self.stage_snapshot_removal(&key, &record, Err)?;
            Ok(record)
        }).collect::<Result<Vec<_>>>();
        let records = match staged {
            Ok(records) => records,
            Err(error) => {
                self.rollback_mutation_delta();
                return Err(error);
            }
        };
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        self.force_commit_with_snapshot_admission((), true)?;

        // The entire group is selected before releasing extent pins. Report
        // those deletions even if post-publication handoff fails.
        for record in &records {
            completed.push(record.summary());
            self.forget_released_snapshot_allocation(record);
        }
        for record in &records {
            if let Err(error) = self.enqueue_released_snapshot_deadlist(record) {
                self.arm_mutation_reopen_fence();
                return Err(error);
            }
        }
        Ok(())
    }

    fn apply_snapshot_prune(
        &mut self,
        names: Vec<String>,
        mut report: SnapshotRetentionReport,
    ) -> Result<SnapshotRetentionReport> {
        for name in names {
            let (summary, record) = match self.delete_snapshot_without_deadlist(&name, Err) {
                Ok(selected) => selected,
                Err(source) => return Err(FileSystemError::SnapshotPruneInterrupted {
                    completed: report.pruned_snapshots.into_iter().map(|snapshot| snapshot.name).collect(),
                    failed: name,
                    source: Box::new(source),
                }),
            };
            report.pruned_snapshots.push(summary);
            if let Err(source) = self.enqueue_released_snapshot_deadlist(&record) {
                self.arm_mutation_reopen_fence();
                return Err(FileSystemError::SnapshotPruneHandoffFailed {
                    completed: report.pruned_snapshots.into_iter().map(|snapshot| snapshot.name).collect(),
                    selected: name,
                    source: Box::new(source),
                });
            }
        }
        Ok(self.finish_snapshot_prune_report(report))
    }

    /// Report a no-op without publishing, or admit the exact targets for deletion.
    pub fn inspect_offline_snapshot_prune(
        &self,
        policy: SnapshotRetentionPolicy,
    ) -> Result<ControlFlow<SnapshotRetentionReport, SnapshotPruneAdmission>> {
        self.ensure_snapshot_authority_consistent()?;
        let (names, report) = self.plan_snapshot_prune(policy.clone());
        if names.is_empty() {
            return Ok(ControlFlow::Break(self.finish_snapshot_prune_report(report)));
        }
        let targets = self.snapshot_prune_targets(&names)?;
        self.check_mirror_prune_retained_manifests()?;
        Ok(ControlFlow::Continue(SnapshotPruneAdmission { policy, targets }))
    }

    /// Replan against the recovered root before deleting any admitted snapshots.
    pub fn prune_admitted_snapshots(
        &mut self,
        admission: SnapshotPruneAdmission,
    ) -> Result<SnapshotRetentionReport> {
        self.ensure_mutation_allowed("prune offline filesystem snapshots")?;
        let (names, report) = self.plan_snapshot_prune(admission.policy);
        let targets = self.snapshot_prune_targets(&names)?;
        if targets != admission.targets {
            return Err(FileSystemError::Unsupported {
                operation: "offline snapshot prune",
                reason: "deletion set changed during writable recovery; inspect and retry",
            });
        }
        self.check_mirror_prune_retained_manifests()?;
        self.apply_snapshot_prune(names, report)
    }

    fn check_mirror_prune_retained_manifests(&self) -> Result<()> {
        self.check_mirror_retained_manifests(|record, source| FileSystemError::SnapshotPruneInterrupted {
            completed: Vec::new(),
            failed: snapshot_record_display_name(record),
            source: Box::new(source),
        })
    }

    pub(crate) fn check_mirror_retained_manifests(
        &self,
        on_unreadable: impl Fn(&SnapshotRecord, FileSystemError) -> FileSystemError,
    ) -> Result<()> {
        let pool = self.store.pool();
        if !pool.has_complete_raw_protection_mirror() {
            return Ok(());
        }
        let primary = pool.raw_primary_store();
        let key = self.filesystem.root_authentication_key;
        let keyspace = self.object_keyspace();
        // The deadlist walker reads other retained roots on the primary,
        // including targets that will only be removed by later deletions.
        for record in self.state.snapshots.values().filter(|record| snapshot_record_retains_data(record)) {
            let root = crate::recovery::root_commit_from_summary(&record.root);
            crate::recovery::read_primary_retention_manifest(primary, &root, key, keyspace)
                .map_err(|source| on_unreadable(record, source))?;
        }
        Ok(())
    }

    fn snapshot_prune_targets(&self, names: &[String]) -> Result<Vec<(String, DatasetRootRef)>> {
        let source = DatasetId::from_bytes(self.mounted_dataset_id());
        names.iter().map(|name| {
            let record = self.state.snapshots.get(name.as_bytes()).ok_or_else(|| {
                FileSystemError::SnapshotNotFound { name: name.clone() }
            })?;
            self.ensure_snapshot_record_authority(record)?;
            self.check_snapshot_manifest(record)?;
            let id = snapshot_record_dataset_id_for_dataset(record, source);
            let reference = self.store.dataset_root(id).copied()
                .ok_or(tidefs_pool_runtime::PoolRuntimeError::MissingRoot(id))?;
            Ok((name.clone(), reference))
        }).collect()
    }

    fn plan_snapshot_prune(
        &self,
        policy: SnapshotRetentionPolicy,
    ) -> (Vec<String>, SnapshotRetentionReport) {
        let evaluated_at_generation = self.state.generation;
        let regular_snapshots = self.regular_snapshots_by_age();
        let excluded_catalog_entries = self
            .state
            .snapshots
            .len()
            .saturating_sub(regular_snapshots.len());

        let mut prune_names = Vec::<Vec<u8>>::new();

        if let Some(max_count) = policy.max_count {
            let prune_count = regular_snapshots.len().saturating_sub(max_count);
            for (name, _) in regular_snapshots.iter().take(prune_count) {
                insert_sorted_snapshot_name(&mut prune_names, name.clone());
            }
        }

        if let Some(max_age_generations) = policy.max_age_generations {
            for (name, record) in &regular_snapshots {
                let age_generations =
                    evaluated_at_generation.saturating_sub(record.created_at_generation);
                if age_generations > max_age_generations {
                    insert_sorted_snapshot_name(&mut prune_names, name.clone());
                }
            }
        }

        let mut prune_snapshot_names = Vec::new();
        let mut skipped_held_snapshots = Vec::new();

        for name in prune_names {
            let Some(record) = self.state.snapshots.get(&name) else {
                continue;
            };
            if record.hold_count > 0 {
                skipped_held_snapshots.push(record.summary());
            } else {
                prune_snapshot_names.push(String::from_utf8_lossy(&name).into_owned());
            }
        }

        sort_snapshot_summaries(&mut skipped_held_snapshots);

        (prune_snapshot_names, SnapshotRetentionReport {
            policy,
            evaluated_at_generation,
            published_generation: evaluated_at_generation,
            pruned_snapshots: Vec::new(),
            retained_snapshots: Vec::new(),
            skipped_held_snapshots,
            excluded_catalog_entries,
        })
    }

    fn finish_snapshot_prune_report(&self, mut report: SnapshotRetentionReport) -> SnapshotRetentionReport {
        if !report.pruned_snapshots.is_empty() {
            report.published_generation = self.state.generation;
            sort_snapshot_summaries(&mut report.pruned_snapshots);
        }
        report.retained_snapshots = self.regular_snapshot_summaries();
        sort_snapshot_summaries(&mut report.retained_snapshots);
        report
    }

    fn regular_snapshots_by_age(&self) -> Vec<(Vec<u8>, SnapshotRecord)> {
        let mut snapshots = self
            .state
            .snapshots
            .iter()
            .filter(|(_, record)| record.kind == SnapshotKind::Snapshot)
            .map(|(name, record)| (name.clone(), record.clone()))
            .collect::<Vec<_>>();
        snapshots.sort_by(|(left_name, left), (right_name, right)| {
            left.created_at_generation
                .cmp(&right.created_at_generation)
                .then_with(|| left_name.cmp(right_name))
        });
        snapshots
    }

    fn regular_snapshot_summaries(&self) -> Vec<SnapshotSummary> {
        self.state
            .snapshots
            .values()
            .filter(|record| record.kind == SnapshotKind::Snapshot)
            .map(SnapshotRecord::summary)
            .collect()
    }
}

fn insert_sorted_snapshot_name(names: &mut Vec<Vec<u8>>, name: Vec<u8>) {
    match names.binary_search(&name) {
        Ok(_) => {}
        Err(index) => names.insert(index, name),
    }
}

fn sort_snapshot_summaries(summaries: &mut [SnapshotSummary]) {
    summaries.sort_by(|left, right| {
        left.created_at_generation
            .cmp(&right.created_at_generation)
            .then_with(|| left.name.cmp(&right.name))
    });
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use crate::{ReclaimQueueEntry, ReclaimQueueFamily};
    use tidefs_recovery_loop::RecoveryPolicy;
    use tidefs_types_reclaim_queue_core::ObjectKey as ReclaimObjectKey;

    fn setup_auth_env() {
        env::set_var("TIDEFS_ROOT_AUTHENTICATION_KEY_HEX", "A".repeat(64));
    }

    fn temp_dir() -> std::path::PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "tidefs-clone-test-{}-{}",
            std::process::id(),
            nanos
        ))
    }

    fn new_fs(dir: &std::path::Path) -> LocalFileSystem {
        use crate::LocalFileSystem;
        use tidefs_local_object_store::StoreOptions;
        setup_auth_env();
        let _ = std::fs::remove_dir_all(dir);
        LocalFileSystem::open_with_options(dir, StoreOptions::default()).expect("open fs")
    }

    fn reopen_fs(dir: &std::path::Path) -> LocalFileSystem {
        use crate::LocalFileSystem;
        use tidefs_local_object_store::StoreOptions;
        setup_auth_env();
        LocalFileSystem::open_with_options(dir, StoreOptions::default()).expect("reopen fs")
    }
    fn seed_file(fs: &mut LocalFileSystem, path: &str, content: &[u8]) {
        use crate::DEFAULT_FILE_PERMISSIONS;
        fs.create_file(path, DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        if !content.is_empty() {
            fs.write_file(path, 0, content).expect("write file");
        }
    }

    fn summary_names(summaries: &[SnapshotSummary]) -> Vec<String> {
        summaries
            .iter()
            .map(|summary| summary.name.clone())
            .collect()
    }

    #[cfg(feature = "replication-io")]
    fn record_root_id(fs: &LocalFileSystem, name: &str) -> Vfssend2Id128 {
        let name = snapshot_name_bytes(name).expect("snapshot name");
        let record = fs.state.snapshots.get(&name).expect("snapshot record");
        snapshot_record_root_id(record)
    }

    fn retained_snapshot_count(fs: &mut LocalFileSystem) -> usize {
        fs.deadlist_local_live_roots().expect("verified live roots").len() - 1
    }

    fn mounted_queue_rows(fs: &LocalFileSystem) -> Vec<(ReclaimObjectKey, ReclaimQueueEntry)> {
        assert!(crate::checkpoint_retirement_enabled(fs.store.pool()));
        fs.filesystem.reclaim_queue.lock().unwrap().entries()
    }

    fn snapshot_manifest_queue_key(fs: &LocalFileSystem, name: &str) -> ReclaimObjectKey {
        let source = fs.snapshot_summary(name).unwrap().source_root;
        let manifest = fs.object_keyspace().transaction_manifest(source.transaction_id);
        assert!(fs.store.pool().raw_primary_store().location_of(manifest).is_some());
        ReclaimObjectKey(*manifest.as_bytes())
    }

    fn isolate_snapshot_manifest_nomination(fs: &LocalFileSystem, name: &str) -> ReclaimObjectKey {
        let manifest = snapshot_manifest_queue_key(fs, name);
        // A live-root update may already have nominated this manifest before
        // the deleting mutation. Remove only that nomination so the test
        // observes what the deletion itself nominates, not earlier work.
        fs.filesystem
            .reclaim_queue
            .lock()
            .unwrap()
            .delete_batch(&[manifest].into_iter().collect())
            .unwrap();
        manifest
    }

    fn mounted_queue_row(fs: &LocalFileSystem, key: ReclaimObjectKey) -> Option<ReclaimQueueEntry> {
        assert!(crate::checkpoint_retirement_enabled(fs.store.pool()));
        fs.filesystem.reclaim_queue.lock().unwrap().get(&key)
    }

    fn catalog_clone_flag(fs: &LocalFileSystem, name: &str) -> bool {
        let catalog_name = format!("root@{name}");
        let dataset_id = fs
            .dataset_catalog()
            .snapshot_lookup(&catalog_name)
            .expect("snapshot catalog lookup");
        let (path, _parent, dataset_type, _creation_txg, flags, _state) = fs
            .dataset_catalog()
            .get_by_id(&dataset_id)
            .expect("snapshot catalog entry");
        assert_eq!(path, catalog_name);
        assert_eq!(dataset_type, DatasetType::Snapshot);
        flags.contains(DatasetFlags::CLONE)
    }

    fn assert_snapshot_authority_error(err: FileSystemError) {
        match err {
            FileSystemError::CorruptState { reason } => assert!(
                reason.contains("snapshot authority"),
                "unexpected corrupt-state reason: {reason}"
            ),
            other => panic!("expected snapshot authority corrupt state, got {other:?}"),
        }
    }

    #[test]
    fn clone_create_delete() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        seed_file(&mut fs, "/test.txt", b"hello");

        let snap = fs.create_snapshot("snap1").expect("create snapshot");
        assert_eq!(snap.name, "snap1");
        assert!(fs.dataset_catalog().contains("root@snap1"));
        assert!(!catalog_clone_flag(&fs, "snap1"));
        assert_eq!(retained_snapshot_count(&mut fs), 1);

        let clone = fs.create_clone("clone1", "snap1").expect("create clone");
        assert_eq!(clone.origin, "snap1");
        assert_eq!(clone.name, "clone1");
        assert!(fs.dataset_catalog().contains("root@clone1"));
        assert!(catalog_clone_flag(&fs, "clone1"));
        assert_eq!(retained_snapshot_count(&mut fs), 2);

        // Verify clone appears in extended listing
        let ext = fs.list_snapshots_extended();
        let clone_entry = ext
            .iter()
            .find(|d| d.name == "clone1")
            .expect("clone in listing");
        assert_eq!(clone_entry.kind, SnapshotKind::Clone);
        assert_eq!(clone_entry.origin.as_deref(), Some("snap1"));

        // Delete clone
        let summary = fs.delete_clone("clone1").expect("delete clone");
        assert_eq!(summary.name, "clone1");
        assert!(!fs.dataset_catalog().contains("root@clone1"));
        assert!(fs.dataset_catalog().contains("root@snap1"));
        assert_eq!(retained_snapshot_count(&mut fs), 1);

        // Clone gone but snapshot remains
        assert!(fs.delete_snapshot("snap1").is_ok());
        assert_eq!(retained_snapshot_count(&mut fs), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn raw_snapshot_release_survives_reopen_and_retires_exact_pairs() {
        use crate::{DeviceIoClass, ReclaimQueueFamily, RootAuthenticationKey, StoreOptions};
        use std::path::PathBuf;
        use tidefs_local_object_store::ObjectKey;

        let dir = tempfile::tempdir().unwrap();
        let member = if let Some(path) = std::env::var_os("TIDEFS_TEST_SNAPSHOT_RELEASE_MEMBER") {
            let path = PathBuf::from(path);
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::FileTypeExt;
                assert!(path.metadata().unwrap().file_type().is_block_device());
            }
            path
        } else {
            let path = dir.path().join("member.img");
            std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
            path
        };
        let open = |policy| {
            let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path(),
                std::slice::from_ref(&member),
                "tidefs",
                tidefs_local_object_store::pool::PoolRedundancyPolicy::default(),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
                policy,
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open(RecoveryPolicy::default());
        fs.enable_idle_reclaim();
        let bytes = |tag: u8| (0..256 * 1024).map(|i| (i as u8).wrapping_add(tag)).collect::<Vec<_>>();
        seed_file(&mut fs, "/guard", b"surviving guard");
        fs.create_snapshot("keep").unwrap();
        seed_file(&mut fs, "/released", &bytes(1));
        fs.create_snapshot("release").unwrap();
        fs.create_clone("last", "release").unwrap();
        fs.write_file("/released", 0, &bytes(2)).unwrap();
        fs.sync_all().unwrap();

        let keyspace = fs.object_keyspace();
        let descriptor = |name| {
            let id = snapshot_record_dataset_id_for_dataset(
                fs.state.snapshots.get(&snapshot_name_bytes(name).unwrap()).unwrap(),
                keyspace.dataset_id(),
            );
            *fs.store.dataset_root(id).unwrap()
        };
        let kept = descriptor("keep");
        let old_descriptors = [descriptor("release"), descriptor("last")];
        let kept_bytes = fs.store.load_dataset_root(kept.dataset_id, tidefs_pool_runtime::DatasetRootKind::Snapshot).unwrap();
        let record = fs.snapshot_summary("release").unwrap().source_root;
        let root = crate::root_commit_from_summary(&record);
        let (_, manifest, _) = crate::recovery::read_pool_authenticated_transaction_manifest(
            fs.store.pool(), &root, RootAuthenticationKey::demo_key(), keyspace,
        ).unwrap();
        let known = keyspace.transaction_manifest(root.transaction_id);
        let chunks: Vec<_> = manifest.entries.into_iter().filter(|entry| {
            entry.role == crate::TransactionManifestObjectRole::VersionedContentChunk
        }).map(|entry| entry.object_key).collect();
        assert!(!chunks.is_empty());
        let released: Vec<_> = { // Only chunks not named by current or surviving guard roots.
            let current = fs.selected_committed_root_summary().unwrap();
            let (_, live, _) = crate::recovery::read_pool_authenticated_transaction_manifest(
                fs.store.pool(), &crate::root_commit_from_summary(&current),
                RootAuthenticationKey::demo_key(), keyspace,
            ).unwrap();
            chunks.into_iter().filter(|key| !live.entries.iter().any(|entry| entry.object_key == *key)).collect()
        };
        assert!(!released.is_empty());
        fs.filesystem.reclaim_queue.lock().unwrap().delete_batch(
            &released.iter().map(|key| ReclaimObjectKey(*key.as_bytes())).collect(),
        ).unwrap();

        fs.delete_snapshot("release").unwrap();
        let queued = |fs: &LocalFileSystem, key: ObjectKey| {
            fs.filesystem.reclaim_queue.lock().unwrap().get(&ReclaimObjectKey(*key.as_bytes()))
                .map(|entry| entry.family)
        };
        assert!(released.iter().all(|&key| queued(&fs, key).is_none()));
        assert_eq!(fs.extract_snapshot_file_from_open_pool("last", "/released").unwrap(), bytes(1));
        fs.delete_clone("last").unwrap();
        assert_eq!(queued(&fs, known), Some(ReclaimQueueFamily::FilesystemMetadata));
        assert!(released.iter().all(|&key| queued(&fs, key) == Some(ReclaimQueueFamily::Extent)));
        fs.filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);

        let mut fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(queued(&fs, known), Some(ReclaimQueueFamily::FilesystemMetadata));
        assert!(released.iter().all(|&key| queued(&fs, key) == Some(ReclaimQueueFamily::Extent)));
        assert_eq!(fs.read_file("/released").unwrap(), bytes(2));
        assert_eq!(fs.extract_snapshot_file_from_open_pool("keep", "/guard").unwrap(), b"surviving guard");
        drop(fs);

        let mut fs = open(RecoveryPolicy::default());
        fs.enable_idle_reclaim();
        let keys: Vec<_> = released.into_iter().chain([known]).collect();
        let pool = fs.store.pool_mut();
        let scratch = vec![0x83; 3 << 20];
        let pads = (0..14).map(|i| ObjectKey::from_name([0xe5, i])).collect::<Vec<_>>();
        for &key in &pads {
            pool.put(DeviceIoClass::Data, key, &scratch).unwrap();
        }
        for &key in &pads[..10] {
            assert!(pool.delete_unreachable_data(key).unwrap());
        }
        pool.sync_all().unwrap();
        assert!(pool.has_raw_online_checkpoint_work());
        // Each candidate still has its exact raw placement and receipt on the
        // predecessor; the real mounted worker must select their omission.
        assert!(keys.iter().all(|&key| pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().is_some()));
        for old in old_descriptors {
            assert!(pool.get_with_current_receipt(DeviceIoClass::Data, old.object_key).unwrap().is_some());
        }

        for _ in 0..128 {
            fs.idle_reclaim_slice(1024, 1024, std::time::Duration::from_secs(1)).unwrap();
            if keys.iter().all(|&key| fs.store.pool().raw_primary_store().version_locations_of(key).is_empty()) {
                break;
            }
        }
        fs.filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let mut fs = open(RecoveryPolicy::ReadOnly);
        for key in keys {
            let raw = fs.store.pool().raw_primary_store();
            assert!(raw.version_locations_of(key).is_empty(), "released birth still selected: {key:?}");
            assert!(fs.store.pool().placement_receipt_for_key(DeviceIoClass::Data, key).unwrap().is_none());
        }
        for old in old_descriptors {
            let pool = fs.store.pool();
            assert!(pool.raw_primary_store().version_locations_of(old.object_key).is_empty(),
                "obsolete snapshot descriptor remains selected: {:?}", old.object_key);
            assert!(pool.placement_receipt_for_key(DeviceIoClass::Data, old.object_key).unwrap().is_none());
        }
        assert_eq!(fs.store.dataset_root(kept.dataset_id), Some(&kept));
        assert_eq!(fs.store.load_dataset_root(kept.dataset_id, tidefs_pool_runtime::DatasetRootKind::Snapshot).unwrap(), kept_bytes);
        assert_eq!(fs.read_file("/released").unwrap(), bytes(2));
        assert_eq!(fs.extract_snapshot_file_from_open_pool("keep", "/guard").unwrap(), b"surviving guard");
    }

    #[test]
    fn snapshot_deadlist_snapshot_delete_enqueues_candidates_and_persists_work() {
        let dir = tempfile::tempdir().unwrap();
        let metadata = dir.path().join("metadata");
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let open = |policy| {
            LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &metadata,
                std::slice::from_ref(&member),
                "tidefs",
                tidefs_local_object_store::pool::PoolRedundancyPolicy::default(),
                crate::StoreOptions::default(),
                crate::RootAuthenticationKey::demo_key(),
                policy,
            ).unwrap()
        };
        let mut fs = open(RecoveryPolicy::default());
        fs.stop_background_scheduler();
        seed_file(&mut fs, "/old.txt", b"snapshot-only data");
        fs.sync_all().unwrap();
        fs.create_snapshot("dead-snap").unwrap();
        fs.truncate_file("/old.txt", 0).unwrap();
        fs.write_file("/old.txt", 0, b"new live bytes").unwrap();
        fs.sync_all().unwrap();
        let manifest = isolate_snapshot_manifest_nomination(&fs, "dead-snap");

        let pinned_extent = ReclaimObjectKey([0xA5; 32]);
        fs.store.pool_mut().raw_primary_store_mut().pin_snapshot_extent("dead-snap", pinned_extent);
        let pinned = |fs: &LocalFileSystem| fs.store.pool().raw_primary_store()
            .snapshot_extent_pin_set().is_pinned(&pinned_extent);
        assert!(pinned(&fs));
        assert_eq!(mounted_queue_row(&fs, manifest), None);
        let summary = fs.delete_snapshot("dead-snap").unwrap();
        assert_eq!(summary.name, "dead-snap");
        assert!(!fs.dataset_catalog().contains("root@dead-snap"));
        assert_eq!(retained_snapshot_count(&mut fs), 0);
        let nomination = ReclaimQueueEntry::new(manifest, -1, ReclaimQueueFamily::FilesystemMetadata);
        assert_eq!(mounted_queue_row(&fs, manifest), Some(nomination));
        assert!(!pinned(&fs));
        // Observe the selected queue, not work that a clean close might publish.
        fs.filesystem.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);

        let reopened = open(RecoveryPolicy::ReadOnly);
        assert_eq!(mounted_queue_row(&reopened, manifest), Some(nomination));
        assert!(!reopened.dataset_catalog().contains("root@dead-snap"));
        assert!(!pinned(&reopened));
        assert_eq!(reopened.read_file("/old.txt").unwrap(), b"new live bytes");
    }

    #[test]
    fn snapshot_deadlist_origin_delete_with_live_clone_skips_shared_root() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);
        fs.stop_background_scheduler();

        seed_file(&mut fs, "/base.txt", b"shared clone root");
        fs.sync_all().expect("sync before snapshot");
        fs.create_snapshot("origin").expect("snapshot");
        fs.create_clone("live-clone", "origin").expect("clone");
        let manifest = isolate_snapshot_manifest_nomination(&fs, "origin");
        assert_eq!(mounted_queue_row(&fs, manifest), None);
        assert_eq!(retained_snapshot_count(&mut fs), 2);

        let deleted = fs.delete_snapshot("origin").expect("delete origin");
        assert_eq!(deleted.name, "origin");
        assert!(!fs.dataset_catalog().contains("root@origin"));
        assert!(fs.dataset_catalog().contains("root@live-clone"));
        assert_eq!(retained_snapshot_count(&mut fs), 1);
        assert_eq!(mounted_queue_row(&fs, manifest), None);
        assert_eq!(fs.extract_snapshot_file_from_open_pool("live-clone", "/base.txt").unwrap(), b"shared clone root");

        drop(fs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_deadlist_clone_delete_enqueues_last_shared_root() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);
        fs.stop_background_scheduler();

        seed_file(&mut fs, "/base.txt", b"clone final root");
        fs.sync_all().expect("sync before snapshot");
        fs.create_snapshot("origin").expect("snapshot");
        fs.create_clone("final-clone", "origin").expect("clone");
        fs.write_file("/base.txt", 0, b"live").unwrap();
        fs.sync_all().unwrap();
        let manifest = isolate_snapshot_manifest_nomination(&fs, "origin");
        assert_eq!(mounted_queue_row(&fs, manifest), None);

        fs.delete_snapshot("origin").expect("delete origin first");
        assert_eq!(mounted_queue_row(&fs, manifest), None);

        let deleted = fs.delete_clone("final-clone").expect("delete clone");
        assert_eq!(deleted.name, "final-clone");
        assert!(!fs.dataset_catalog().contains("root@final-clone"));
        assert_eq!(retained_snapshot_count(&mut fs), 0);
        assert_eq!(mounted_queue_row(&fs, manifest), Some(
            ReclaimQueueEntry::new(manifest, -1, ReclaimQueueFamily::FilesystemMetadata),
        ));

        drop(fs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_deadlist_held_snapshot_refusal_does_not_enqueue() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);
        fs.stop_background_scheduler();

        seed_file(&mut fs, "/held.txt", b"held snapshot");
        fs.sync_all().expect("sync before snapshot");
        fs.create_snapshot("held").expect("snapshot");
        fs.hold_snapshot("held").expect("hold snapshot");
        let before = mounted_queue_rows(&fs);

        let err = fs.delete_snapshot("held").expect_err("held delete refused");
        assert!(matches!(
            err,
            FileSystemError::SnapshotHeld { hold_count: 1, .. }
        ));
        assert!(fs.dataset_catalog().contains("root@held"));
        assert_eq!(retained_snapshot_count(&mut fs), 1);
        assert_eq!(mounted_queue_rows(&fs), before);

        drop(fs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clone_promote() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        seed_file(&mut fs, "/data.bin", b"original");

        fs.create_snapshot("origin").expect("snapshot");
        let clone = fs.create_clone("myclone", "origin").expect("clone");
        assert_eq!(clone.origin, "origin");
        assert!(catalog_clone_flag(&fs, "myclone"));
        assert_eq!(retained_snapshot_count(&mut fs), 2);

        // Promote
        let report = fs.promote_clone("myclone").expect("promote");
        assert_eq!(report.previous_origin, "origin");
        assert!(!catalog_clone_flag(&fs, "myclone"));
        assert_eq!(retained_snapshot_count(&mut fs), 2);

        // Now it's a regular snapshot
        let ext = fs.list_snapshots_extended();
        let entry = ext
            .iter()
            .find(|d| d.name == "myclone")
            .expect("still exists");
        assert_eq!(entry.kind, SnapshotKind::Snapshot);
        assert!(entry.origin.is_none());

        // Can delete both now
        fs.delete_snapshot("myclone").expect("delete promoted");
        assert_eq!(retained_snapshot_count(&mut fs), 1);
        fs.delete_snapshot("origin").expect("delete origin");
        assert_eq!(retained_snapshot_count(&mut fs), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn vfssend2_promotion_mutation_uses_clone_lifecycle() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("origin").expect("snapshot");
        fs.create_clone("myclone", "origin").expect("clone");
        let root_id = record_root_id(&fs, "myclone");

        let report = fs
            .apply_vfssend2_snapshot_mutation(&SnapshotMutation::promote(root_id, "myclone"))
            .expect("apply promotion");

        match report {
            SnapshotMutationApplyReport::Promoted(report) => {
                assert_eq!(report.name, "myclone");
                assert_eq!(report.previous_origin, "origin");
            }
            other => panic!("expected promotion report, got {other:?}"),
        }
        let entry = fs
            .list_snapshots_extended()
            .into_iter()
            .find(|entry| entry.name == "myclone")
            .expect("promoted entry");
        assert_eq!(entry.kind, SnapshotKind::Snapshot);
        assert!(entry.origin.is_none());
        assert!(!catalog_clone_flag(&fs, "myclone"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn vfssend2_promotion_rejects_unknown_clone_root() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("origin").expect("snapshot");
        fs.create_clone("myclone", "origin").expect("clone");
        let mut unknown_root_id = record_root_id(&fs, "myclone");
        unknown_root_id[0] ^= 0xaa;

        let err = fs
            .apply_vfssend2_snapshot_mutation(&SnapshotMutation::promote(
                unknown_root_id,
                "myclone",
            ))
            .unwrap_err();

        match err {
            FileSystemError::LifecycleError { reason } => {
                assert!(
                    reason.contains("unknown clone root"),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected lifecycle error, got {other:?}"),
        }
        let entry = fs
            .list_snapshots_extended()
            .into_iter()
            .find(|entry| entry.name == "myclone")
            .expect("clone remains");
        assert_eq!(entry.kind, SnapshotKind::Clone);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn vfssend2_deletion_mutation_defers_held_snapshot() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("held").expect("snapshot");
        let root_id = record_root_id(&fs, "held");
        fs.hold_snapshot_tagged("held", Some("receive"))
            .expect("hold");

        let report = fs
            .apply_vfssend2_snapshot_mutation(&SnapshotMutation::delete(root_id, "held"))
            .expect("defer held deletion");

        match report {
            SnapshotMutationApplyReport::DeleteDeferred(deferral) => {
                assert_eq!(deferral.name, "held");
                assert_eq!(deferral.root_id, root_id);
                assert_eq!(deferral.kind, SnapshotKind::Snapshot);
                assert_eq!(deferral.hold_count, 1);
                assert_eq!(deferral.hold_tag.as_deref(), Some("receive"));
            }
            other => panic!("expected deferred deletion, got {other:?}"),
        }
        assert!(fs.snapshot_summary("held").is_ok());

        fs.release_snapshot("held").expect("release");
        let report = fs
            .apply_vfssend2_snapshot_mutation(&SnapshotMutation::delete(root_id, "held"))
            .expect("delete after release");
        assert!(matches!(report, SnapshotMutationApplyReport::Deleted(_)));
        assert!(matches!(
            fs.snapshot_summary("held"),
            Err(FileSystemError::SnapshotNotFound { .. })
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn vfssend2_deletion_mutation_uses_clone_delete_lifecycle() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("origin").expect("snapshot");
        fs.create_clone("clone1", "origin").expect("clone");
        let root_id = record_root_id(&fs, "clone1");

        let report = fs
            .apply_vfssend2_snapshot_mutation(&SnapshotMutation::delete(root_id, "clone1"))
            .expect("delete clone");

        match report {
            SnapshotMutationApplyReport::Deleted(summary) => assert_eq!(summary.name, "clone1"),
            other => panic!("expected deletion report, got {other:?}"),
        }
        assert!(fs.list_clones().is_empty());
        assert!(fs.snapshot_summary("origin").is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn vfssend2_deletion_mutation_records_deadlist_failure_without_blocking_receive() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        seed_file(&mut fs, "/retained.bin", b"deadlist receive trigger");
        fs.create_snapshot("released").expect("snapshot");
        let root_id = record_root_id(&fs, "released");
        let released = fs
            .snapshot_summary("released")
            .expect("released snapshot summary");
        fs.store
            .pool_mut()
            .put(
                tidefs_local_object_store::DeviceIoClass::Metadata,
                crate::object_keys::transaction_manifest_object_key(released.source_transaction_id),
                b"corrupt released root manifest",
            )
            .expect("corrupt released root manifest");

        // A native deletion has no result for a deferred deadlist. It must
        // still fail before selecting a catalog without the snapshot.
        let before = fs.selected_current_root_summary().expect("selected root before native delete");
        fs.delete_snapshot("released").expect_err("native delete must refuse corrupt manifest");
        assert_eq!(fs.selected_current_root_summary().unwrap(), before);
        assert_eq!(fs.snapshot_summary("released").unwrap(), released);

        let report = fs
            .apply_vfssend2_snapshot_mutation(&SnapshotMutation::delete(root_id, "released"))
            .expect("receive delete should not fail on deadlist derivation");

        match report {
            SnapshotMutationApplyReport::DeletedWithDeferredDeadlist { summary, deadlist } => {
                assert_eq!(summary.name, "released");
                assert_eq!(deadlist.name, "released");
                assert_eq!(deadlist.root_id, root_id);
                assert_eq!(deadlist.kind, SnapshotKind::Snapshot);
                assert_eq!(
                    deadlist.source_transaction_id,
                    released.source_transaction_id
                );
                assert_eq!(deadlist.source_generation, released.source_generation);
                assert!(
                    deadlist.reason.contains("manifest")
                        || deadlist.reason.contains("Decode")
                        || deadlist.reason.contains("decode"),
                    "deadlist failure should record the derivation error, got {}",
                    deadlist.reason
                );
            }
            other => panic!("expected deferred deadlist report, got {other:?}"),
        }
        assert!(matches!(
            fs.snapshot_summary("released"),
            Err(FileSystemError::SnapshotNotFound { .. })
        ));

        drop(fs);
        let fs = reopen_fs(&dir);
        assert!(matches!(fs.snapshot_summary("released"), Err(FileSystemError::SnapshotNotFound { .. })));
        assert_eq!(fs.read_file("/retained.bin").unwrap(), b"deadlist receive trigger");
        drop(fs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "replication-io")]
    #[test]
    fn received_delete_refuses_corrupt_surviving_snapshot_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let mut fs = new_fs(dir.path());
        seed_file(&mut fs, "/f", b"first");
        let keep = fs.create_snapshot("keep").unwrap();
        fs.write_file("/f", 0, b"later").unwrap();
        let remove = fs.create_snapshot("remove").unwrap();
        assert_ne!(keep.source_transaction_id, remove.source_transaction_id);
        let id = record_root_id(&fs, "remove");
        let before = fs.selected_current_root_summary().unwrap();
        fs.store.pool_mut().put(
            tidefs_local_object_store::DeviceIoClass::Metadata,
            crate::object_keys::transaction_manifest_object_key(keep.source_transaction_id),
            b"corrupt retained manifest",
        ).unwrap();
        let error = fs.apply_vfssend2_snapshot_mutation(&SnapshotMutation::delete(id, "remove"))
            .expect_err("a corrupt surviving manifest is not a deferred release");
        assert!(matches!(error, FileSystemError::CorruptState { reason: "transaction manifest checksum does not match root commit" }));
        assert_eq!(fs.selected_current_root_summary().unwrap(), before);
        assert_eq!(fs.snapshot_summary("remove").unwrap(), remove);
        assert_eq!(fs.snapshot_summary("keep").unwrap(), keep);
        assert_eq!(fs.read_file("/f").unwrap(), b"later");
    }

    #[test]
    fn clone_reopen_refuses_missing_catalog_authority() {
        let dir = temp_dir();
        {
            let mut fs = new_fs(&dir);
            seed_file(&mut fs, "/data.bin", b"clone-reconcile");
            fs.create_snapshot("snap1").expect("snapshot");
            fs.create_clone("clone1", "snap1").expect("clone");
            fs.dataset_catalog_mut()
                .expect("access dataset catalog")
                .destroy("root@clone1")
                .expect("remove clone catalog entry");
            fs.persist_dataset_catalog()
                .expect("persist missing clone catalog entry");
            assert!(!fs.dataset_catalog().contains("root@clone1"));
        }

        use tidefs_local_object_store::StoreOptions;
        setup_auth_env();
        let err = LocalFileSystem::open_with_options(&dir, StoreOptions::default())
            .expect_err("reopen must refuse missing canonical snapshot catalog authority");
        assert!(matches!(
            err,
            FileSystemError::CorruptState {
                reason: "canonical Pool catalog does not match filesystem snapshot state"
            }
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_rejects_snapshot_catalog_authority_mismatch() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        seed_file(&mut fs, "/data.bin", b"catalog-mismatch");
        fs.create_snapshot("snap1").expect("snapshot");
        fs.dataset_catalog_mut()
            .expect("access dataset catalog")
            .destroy("root@snap1")
            .expect("remove snapshot catalog entry");

        let err = fs.rollback_to_snapshot("snap1").unwrap_err();
        assert_snapshot_authority_error(err);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clone_rejects_duplicate_name() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("snap1").expect("snapshot");
        fs.create_clone("clone1", "snap1").expect("first clone");

        let err = fs.create_clone("clone1", "snap1").unwrap_err();
        assert!(matches!(err, FileSystemError::SnapshotAlreadyExists { .. }));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clone_rejects_self_reference() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("snap1").expect("snapshot");
        let err = fs.create_clone("snap1", "snap1").unwrap_err();
        assert!(matches!(err, FileSystemError::Unsupported { .. }));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hold_and_release() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("important").expect("snapshot");

        // Hold it
        let info = fs.hold_snapshot("important").expect("hold");
        assert_eq!(info.hold_count, 1);

        // Cannot delete while held
        let err = fs.delete_snapshot("important").unwrap_err();
        assert!(matches!(err, FileSystemError::SnapshotHeld { .. }));

        // Release
        let info = fs.release_snapshot("important").expect("release");
        assert_eq!(info.hold_count, 0);

        // Now deletable
        fs.delete_snapshot("important")
            .expect("delete after release");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hold_on_clone() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("origin").expect("snapshot");
        fs.create_clone("myclone", "origin").expect("clone");

        fs.hold_snapshot("myclone").expect("hold clone");

        let err = fs.delete_clone("myclone").unwrap_err();
        assert!(matches!(err, FileSystemError::SnapshotHeld { .. }));

        fs.release_snapshot("myclone").expect("release");
        fs.delete_clone("myclone").expect("delete clone");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bookmark_create_delete() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("snap1").expect("snapshot");
        fs.set_auto_commit(false).unwrap();

        let bm = fs
            .create_bookmark("repl-anchor", "snap1")
            .expect("bookmark");
        assert_eq!(bm.name, "repl-anchor");
        assert_eq!(bm.source_snapshot, "snap1");
        assert_eq!(fs.uncommitted_mutation_count(), 0);

        let bookmarks = fs.list_bookmarks();
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].name, "repl-anchor");

        // Cannot hold a bookmark
        let err = fs.hold_snapshot("repl-anchor").unwrap_err();
        assert!(matches!(err, FileSystemError::HoldOnBookmark { .. }));

        // Delete bookmark
        fs.delete_bookmark("repl-anchor").expect("delete bookmark");
        assert!(fs.list_bookmarks().is_empty());
        assert_eq!(fs.uncommitted_mutation_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multiple_holds() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("critical").expect("snapshot");

        fs.hold_snapshot("critical").expect("hold 1");
        fs.hold_snapshot("critical").expect("hold 2");
        fs.hold_snapshot("critical").expect("hold 3");

        let info = fs.hold_info("critical").expect("hold info");
        assert_eq!(info.hold_count, 3);

        // One release doesn't free it
        fs.release_snapshot("critical").expect("release 1");
        let err = fs.delete_snapshot("critical").unwrap_err();
        assert!(matches!(err, FileSystemError::SnapshotHeld { .. }));

        // Release all
        fs.release_snapshot("critical").expect("release 2");
        fs.release_snapshot("critical").expect("release 3");

        fs.delete_snapshot("critical")
            .expect("delete after all releases");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clone_origin_tracking() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("base").expect("snapshot");
        fs.create_clone("fork", "base").expect("clone");

        let origin = fs.clone_origin("fork").expect("origin query");
        assert_eq!(origin, Some("base".to_string()));

        // Non-clone has no origin
        assert_eq!(fs.clone_origin("base").unwrap(), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_prunes_oldest_regular_snapshots_by_count() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("old").expect("old snapshot");
        fs.create_snapshot("middle").expect("middle snapshot");
        fs.create_snapshot("new").expect("new snapshot");

        let report = fs
            .prune_snapshots(SnapshotRetentionPolicy::retain_latest(2))
            .expect("prune snapshots");

        assert_eq!(summary_names(&report.pruned_snapshots), vec!["old"]);
        assert_eq!(
            summary_names(&report.retained_snapshots),
            vec!["middle", "new"]
        );
        assert!(report.skipped_held_snapshots.is_empty());
        assert!(fs.snapshot_summary("old").is_err());
        assert!(fs.snapshot_summary("middle").is_ok());
        assert!(fs.snapshot_summary("new").is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_prune_removes_catalog_entry_and_retained_root() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("old").expect("old snapshot");
        fs.create_snapshot("middle").expect("middle snapshot");
        fs.create_snapshot("new").expect("new snapshot");

        assert!(fs.dataset_catalog().contains("root@old"));
        assert!(fs.dataset_catalog().contains("root@middle"));
        assert!(fs.dataset_catalog().contains("root@new"));
        assert_eq!(retained_snapshot_count(&mut fs), 3);

        let report = fs
            .prune_snapshots(SnapshotRetentionPolicy::retain_latest(2))
            .expect("prune snapshots");

        assert_eq!(summary_names(&report.pruned_snapshots), vec!["old"]);
        assert!(fs.snapshot_summary("old").is_err());
        assert!(!fs.dataset_catalog().contains("root@old"));
        assert!(fs.dataset_catalog().contains("root@middle"));
        assert!(fs.dataset_catalog().contains("root@new"));
        assert_eq!(retained_snapshot_count(&mut fs), 2);
        fs.sync_all().expect("sync pruned snapshot state");
        drop(fs);

        let mut fs = reopen_fs(&dir);
        assert!(fs.snapshot_summary("old").is_err());
        assert!(!fs.dataset_catalog().contains("root@old"));
        assert!(fs.dataset_catalog().contains("root@middle"));
        assert!(fs.dataset_catalog().contains("root@new"));
        assert_eq!(retained_snapshot_count(&mut fs), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_prunes_regular_snapshots_by_generation_age() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("old").expect("old snapshot");
        fs.create_snapshot("middle").expect("middle snapshot");
        fs.create_snapshot("new").expect("new snapshot");

        let report = fs
            .prune_snapshots(SnapshotRetentionPolicy::retain_generations(1))
            .expect("prune snapshots");

        assert_eq!(summary_names(&report.pruned_snapshots), vec!["old"]);
        assert_eq!(
            summary_names(&report.retained_snapshots),
            vec!["middle", "new"]
        );
        assert!(report.skipped_held_snapshots.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_skips_held_snapshots_that_match_policy() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("held-old").expect("old snapshot");
        fs.create_snapshot("middle").expect("middle snapshot");
        fs.create_snapshot("new").expect("new snapshot");
        fs.hold_snapshot("held-old").expect("hold old snapshot");

        let report = fs
            .prune_snapshots(SnapshotRetentionPolicy::retain_latest(1))
            .expect("prune snapshots");

        assert_eq!(summary_names(&report.pruned_snapshots), vec!["middle"]);
        assert_eq!(
            summary_names(&report.skipped_held_snapshots),
            vec!["held-old"]
        );
        assert_eq!(
            summary_names(&report.retained_snapshots),
            vec!["held-old", "new"]
        );
        assert!(fs.snapshot_summary("held-old").is_ok());
        assert!(fs.snapshot_summary("middle").is_err());
        assert!(fs.snapshot_summary("new").is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_excludes_clones_and_bookmarks() {
        let dir = temp_dir();
        let mut fs = new_fs(&dir);

        fs.create_snapshot("base").expect("base snapshot");
        fs.create_snapshot("extra").expect("extra snapshot");
        fs.create_clone("base-clone", "base").expect("clone");
        fs.create_bookmark("base-bookmark", "base")
            .expect("bookmark");

        let report = fs
            .prune_snapshots(SnapshotRetentionPolicy::retain_latest(0))
            .expect("prune snapshots");

        assert_eq!(
            summary_names(&report.pruned_snapshots),
            vec!["base", "extra"]
        );
        assert_eq!(report.excluded_catalog_entries, 2);
        assert!(report.retained_snapshots.is_empty());

        let entries = fs.list_snapshots_extended();
        assert!(entries
            .iter()
            .any(|entry| entry.name == "base-clone" && entry.kind == SnapshotKind::Clone));
        assert!(entries
            .iter()
            .any(|entry| entry.name == "base-bookmark" && entry.kind == SnapshotKind::Bookmark));
        assert!(!entries
            .iter()
            .any(|entry| entry.name == "base" || entry.name == "extra"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Clone divergence: writable snapshot data integrity ────────────────

    /// Full clone-divergence lifecycle test.
    ///
    /// 1. Write original data, sync, take a snapshot, create a writable clone.
    /// 2. Overwrite — the current state diverges from the snapshot/clone.
    /// 3. Roll back to the clone and verify the clone preserved the original
    ///    snapshot data (in-memory rollback works).
    /// 4. Write brand-new data into the activated clone, diverging from the
    ///    now-abandoned current state.
    ///
    /// Tier 3 crate validation: clone writable lifecycle correctly separates
    /// origin, snapshot, and clone contents during in-memory divergence.
    ///
    /// Known limitation: rollback_to_snapshot committed state does not persist
    /// across close/reopen (separate rollback-persistence issue).
    #[test]
    fn clone_writable_divergence() {
        let dir = temp_dir();
        let og_data = b"original-snapshot-data-v1";
        let overwrite_data = b"overwritten-after-snapshot";
        let clone_data = b"clone-diverged-write-data";

        {
            let mut fs = new_fs(&dir);
            seed_file(&mut fs, "/doc.txt", og_data);
            let readback = fs.read_file("/doc.txt").expect("read original");
            assert_eq!(readback, og_data);

            fs.sync_all().expect("sync before snapshot");

            let snap = fs.create_snapshot("origin-snap").expect("snapshot");
            assert_eq!(snap.name, "origin-snap");

            let clone = fs
                .create_clone("writable-clone", "origin-snap")
                .expect("clone");
            assert_eq!(clone.origin, "origin-snap");
            assert_eq!(clone.source_transaction_id, snap.source_transaction_id);

            // Diverge: current state overwrites, diverging from snapshot/clone
            fs.write_file("/doc.txt", 0, overwrite_data)
                .expect("overwrite");
            fs.sync_all().expect("sync after overwrite");
            let diverged = fs.read_file("/doc.txt").expect("read diverged");
            assert_eq!(
                diverged, overwrite_data,
                "current state must diverge from clone with overwrite"
            );

            // Rollback to clone restores original snapshot data
            let report = fs
                .rollback_to_snapshot("writable-clone")
                .expect("rollback to clone");
            assert_eq!(report.snapshot.name, "writable-clone");

            let restored = fs.read_file("/doc.txt").expect("read after rollback");
            assert_eq!(
                restored, og_data,
                "rollback to clone must restore snapshot data"
            );

            // Clone is writable: writes diverge from original snapshot
            fs.write_file("/doc.txt", 0, clone_data)
                .expect("write clone data");
            fs.sync_all().expect("sync clone data");
            let clone_readback = fs.read_file("/doc.txt").expect("read clone write");
            assert_eq!(clone_readback, clone_data, "clone writes must persist");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Clone divergence: writable snapshot data integrity across remount ──

    /// Full clone-divergence lifecycle test with cross-remount persistence.
    ///
    /// 1. Write original data, sync, take a snapshot, create a writable clone.
    /// 2. Overwrite — the current state diverges from the snapshot/clone.
    /// 3. Roll back to the clone and verify the clone preserved the original
    ///    snapshot data.
    /// 4. Write brand-new data into the activated clone (diverging from the
    ///    now-abandoned current state).
    /// 5. Close and reopen — verify the clone's written data survived remount.
    ///
    /// Tier 3 crate validation: clone writable lifecycle correctly separates
    /// origin, snapshot, and clone contents across remount.
    #[test]
    fn clone_writable_divergence_across_remount() {
        let dir = temp_dir();
        let og_data = b"original-snapshot-data-v1";
        let overwrite_data = b"overwritten-after-snapshot";
        let clone_data = b"clone-diverged-write-data";

        // Phase 1 — create origin, snapshot, clone, overwrite, rollback, write clone data.
        {
            let mut fs = new_fs(&dir);
            seed_file(&mut fs, "/doc.txt", og_data);
            let readback = fs.read_file("/doc.txt").expect("read original");
            assert_eq!(readback, og_data);
            fs.sync_all().expect("sync before snapshot");

            let snap = fs.create_snapshot("origin-snap").expect("snapshot");
            assert_eq!(snap.name, "origin-snap");

            let clone = fs
                .create_clone("writable-clone", "origin-snap")
                .expect("clone");
            assert_eq!(clone.origin, "origin-snap");
            assert_eq!(clone.source_transaction_id, snap.source_transaction_id);

            // Current state diverges from snapshot/clone
            fs.write_file("/doc.txt", 0, overwrite_data)
                .expect("overwrite");
            fs.sync_all().expect("sync after overwrite");
            let diverged = fs.read_file("/doc.txt").expect("read diverged");
            assert_eq!(
                diverged, overwrite_data,
                "current state must show overwritten data, diverging from clone"
            );

            // Rollback to clone restores snapshot-preserved data
            let report = fs
                .rollback_to_snapshot("writable-clone")
                .expect("rollback to clone");
            assert_eq!(report.snapshot.name, "writable-clone");

            let restored = fs.read_file("/doc.txt").expect("read after rollback");
            assert_eq!(
                restored, og_data,
                "rollback to clone must restore origin snapshot data"
            );

            // Clone is writable: new writes diverge from the original snapshot
            fs.write_file("/doc.txt", 0, clone_data)
                .expect("write clone data");
            fs.sync_all().expect("sync clone data");
            let clone_readback = fs.read_file("/doc.txt").expect("read clone write");
            assert_eq!(
                clone_readback, clone_data,
                "clone writes must persist in current state"
            );
            // Drop commits via Drop::do_commit + store.sync_all
        }

        // Phase 2 — reopen: clone-written data survived.
        {
            let fs = reopen_fs(&dir);

            let after_remount = fs.read_file("/doc.txt").expect("read after remount");
            assert_eq!(
                after_remount, clone_data,
                "clone-written data must survive close/reopen"
            );

            // Snapshot and clone metadata also survived
            let ext = fs.list_snapshots_extended();
            let clone_entry = ext
                .iter()
                .find(|d| d.name == "writable-clone")
                .expect("clone must survive remount");
            assert_eq!(clone_entry.kind, SnapshotKind::Clone);
            assert_eq!(clone_entry.origin.as_deref(), Some("origin-snap"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Snapshot and clone metadata integrity across close/reopen.
    #[test]
    fn snapshot_and_clone_metadata_survive_remount() {
        let dir = temp_dir();
        let data = b"metadata-persistence-data";

        {
            let mut fs = new_fs(&dir);
            seed_file(&mut fs, "/data.bin", data);
            fs.sync_all().expect("sync after write");

            let snap = fs.create_snapshot("snap1").expect("snapshot");
            assert_eq!(snap.name, "snap1");

            let clone = fs.create_clone("clone1", "snap1").expect("clone");
            assert_eq!(clone.origin, "snap1");
        }

        // Reopen and verify snapshot/clone metadata survived.
        {
            let fs = reopen_fs(&dir);

            let snaps = fs.list_snapshots();
            assert_eq!(snaps.len(), 2, "snapshot and clone must survive remount");
            let snap_names: Vec<&str> = snaps.iter().map(|s| s.name.as_str()).collect();
            assert!(
                snap_names.contains(&"snap1"),
                "snap1 must be present: {snap_names:?}"
            );
            assert!(
                snap_names.contains(&"clone1"),
                "clone1 must be present: {snap_names:?}"
            );

            let clones = fs.list_clones();
            assert_eq!(clones.len(), 1, "clone must survive remount");
            assert_eq!(clones[0].name, "clone1");
            assert_eq!(clones[0].origin, "snap1");

            let origin = fs.clone_origin("clone1").expect("origin query");
            assert_eq!(origin, Some("snap1".to_string()));

            // The file data should also survive remount
            let readback = fs.read_file("/data.bin").expect("read after remount");
            assert_eq!(readback, data);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
