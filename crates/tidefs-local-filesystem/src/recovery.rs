// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::directory_table::{directory_inode, load_directory, DirectoryTable};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use rayon::prelude::*;

use tidefs_dataset_lifecycle::{DatasetId, DatasetType};
use tidefs_local_object_store::{
    checksum64,
    pool::{
        is_strict_read_authority_error, PendingReplicatedRepairRecoveryEvidence, PlacementReceipt,
        Pool, PoolRedundancyPolicy, RawProtectionIdentity, ReplicatedTargetReadOutcome,
    },
    CrashInjectionPoint, DeviceIoClass, IntegrityDigest64, LocalObjectStore, ObjectKey,
    ObjectLocation, StoreError,
};
use tidefs_pool_runtime::{DatasetRootKind, PoolRuntime};
use tidefs_types_vfs_core::{Generation, InodeId, NodeKind, ROOT_INODE_ID};

use crate::allocation_bytes;
use crate::constants::*;
use crate::content::MountedContentReadAuthority;
use crate::content_allocation_entries_for_state_pool;
use crate::crash_hooks::check_crash_hook;
use crate::encoding::*;
use crate::error::FileSystemError;
use crate::helpers::*;
use crate::intent_log::{
    intent_log_requires_commit_after, replay_uncommitted, replay_uncommitted_with_pool, IntentLog,
    IntentLogRootAnchor,
};
use crate::merge_allocation_entries;
use crate::object_keys::*;
#[cfg(test)]
use crate::persistence::persist_state_with_pool_at_transaction;
use crate::persistence::{
    manifest_page_keys, manifest_requires_pages, next_mounted_commit_transaction_id,
    persist_state_with_runtime_at_vacant_successor, read_transaction_manifest_payload,
    root_slot_for_transaction,
};
use crate::read_content_from_store;
use crate::read_content_layout_from_store;
use crate::records::*;
use crate::types::*;
use crate::{is_skippable_recovery_error, is_skippable_store_error};
use crate::{
    transaction_manifest_entries_for_existing_content,
    transaction_manifest_entries_for_pool_content_in_keyspace,
};
use crate::{DatasetInodeAuthority, FileSystemState, QuotaTable, Result, ROOT_DATASET_ID};
use tidefs_recovery_loop::RecoveryPolicy;
use tidefs_space_accounting::SpaceAccounting;
use tidefs_types_space_accounting_core::SpaceDomainId;
pub(crate) fn initial_state() -> FileSystemState {
    initial_state_for_dataset(tidefs_pool_runtime::ROOT_DATASET_ID)
}

pub(crate) fn initial_state_for_dataset(dataset_id: DatasetId) -> FileSystemState {
    let inode_authority = DatasetInodeAuthority::fresh_root(*dataset_id.as_bytes());
    let root_inode_id = inode_authority.root_inode_id();
    let root = InodeRecord {
        rdev: 0,
        inode_id: root_inode_id,
        generation: Generation::new(1),
        facets: NodeKind::Dir.to_facets(),
        mode: mode_for_kind(NodeKind::Dir, DEFAULT_DIRECTORY_PERMISSIONS),
        uid: 0,
        gid: 0,
        nlink: 2,
        size: 0,
        data_version: 1,
        metadata_version: 1,
        posix_time: PosixTimeRecord::now(),
        xattrs: BTreeMap::new(),
        dir_storage_kind: 0,
        xattr_storage_kind: 0,
        dir_rev: 0,
        subtree_rev: 0,
    };
    let mut inodes = BTreeMap::new();
    inodes.insert(root_inode_id, root);
    let mut directories = BTreeMap::new();
    directories.insert(root_inode_id, DirectoryTable::new());
    FileSystemState {
        inode_authority,
        generation: 1,
        inodes: Arc::new(inodes),
        directories: Arc::new(directories),
        snapshots: BTreeMap::new(),
        dirty_content: BTreeSet::new(),
        dirty_inodes: BTreeSet::new(),
        dirty_dirs: BTreeSet::new(),
        quota_table: QuotaTable::new(),
        space_accounting: SpaceAccounting::empty(),
        committed_inode_keys: BTreeMap::new(),
        committed_directory_keys: BTreeMap::new(),
        known_inode_ids: {
            let mut ids = BTreeSet::new();
            ids.insert(root_inode_id);
            ids
        },
        corrupted_inodes: BTreeSet::new(),
        change_streams: BTreeMap::new(),
        extent_maps: Arc::new(Mutex::new(BTreeMap::new())),
        dirty_extent_maps: BTreeSet::new(),
        last_extent_map_write_tx: BTreeMap::new(),
        selected_extent_groups: Arc::default(),
        content_compression_policy: ContentCompressionPolicy::default(),
    }
}

fn namespace_entry_matches_target_inode(entry: &NamespaceEntry, target: &InodeRecord) -> bool {
    entry.inode_id == target.inode_id
        && entry.facets() == target.facets()
        && entry.kind() == target.kind()
}

pub(crate) struct RootSelection {
    report: RecoveryProbeReport,
    state: Option<FileSystemState>,
    #[cfg(test)]
    selected_root: Option<CommittedRootSummary>,
}

#[derive(Clone)]
struct QuorumRootCandidate {
    root: RootCommitRecord,
    supporting_store_indices: BTreeSet<usize>,
}

struct QuorumRootCandidateScan {
    roots_by_transaction: BTreeMap<u64, Vec<QuorumRootCandidate>>,
    root_slots_seen: u64,
    root_candidate_locations_seen: u64,
    skipped_root_candidates: u64,
    checked_transaction_manifests: u64,
    first_candidate_io_error: Option<FileSystemError>,
}

#[derive(Clone)]
struct ValidatedCommittedRoot {
    candidate: QuorumRootCandidate,
    state: FileSystemState,
}

struct RecoveryAuditDetails {
    report: RecoveryAuditReport,
    validated_roots: Vec<ValidatedCommittedRoot>,
    quorum_candidates: Vec<QuorumRootCandidate>,
}

trait CommittedRootRecoverySource {
    fn raw_store(&self) -> &LocalObjectStore;

    fn load_committed_state(
        &mut self,
        root: &RootCommitRecord,
        supporting_store_indices: &BTreeSet<usize>,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<FileSystemState>;

    fn read_current_content_for_retention(&self, key: ObjectKey) -> Result<Option<Vec<u8>>>;

    fn load_online_verifier_state(
        &mut self,
        root: &RootCommitRecord,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<FileSystemState>;

    fn online_verifier_content_counts(&self, state: &FileSystemState) -> Result<(u64, u64)>;
}

impl CommittedRootRecoverySource for LocalObjectStore {
    fn raw_store(&self) -> &LocalObjectStore {
        self
    }

    fn load_committed_state(
        &mut self,
        root: &RootCommitRecord,
        supporting_store_indices: &BTreeSet<usize>,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<FileSystemState> {
        load_state_from_transaction_store_candidate(
            self,
            root,
            supporting_store_indices,
            root_authentication_key,
        )
    }

    fn read_current_content_for_retention(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        Ok(self.get(key)?)
    }

    fn load_online_verifier_state(
        &mut self,
        root: &RootCommitRecord,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<FileSystemState> {
        load_state_from_transaction(self, root, root_authentication_key)
    }

    fn online_verifier_content_counts(&self, state: &FileSystemState) -> Result<(u64, u64)> {
        online_verifier_content_counts(self, state)
    }
}

impl CommittedRootRecoverySource for Pool {
    fn raw_store(&self) -> &LocalObjectStore {
        self.raw_primary_store()
    }

    fn load_committed_state(
        &mut self,
        root: &RootCommitRecord,
        supporting_store_indices: &BTreeSet<usize>,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<FileSystemState> {
        load_state_from_transaction_pool_candidate(
            self,
            root,
            supporting_store_indices,
            root_authentication_key,
        )
        .map_err(pool_candidate_content_error)
    }

    fn read_current_content_for_retention(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
        self.get_with_current_receipt(DeviceIoClass::Data, key)
            .map(|content| content.map(|(bytes, _receipt)| bytes))
            .map_err(FileSystemError::from)
            .map_err(pool_candidate_content_error)
    }

    fn load_online_verifier_state(
        &mut self,
        root: &RootCommitRecord,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<FileSystemState> {
        load_state_from_transaction_pool(self, root, root_authentication_key)
    }

    fn online_verifier_content_counts(&self, state: &FileSystemState) -> Result<(u64, u64)> {
        online_verifier_content_counts_pool(self, state)
    }
}

fn pool_candidate_content_error(error: FileSystemError) -> FileSystemError {
    let is_content_authority_failure = match &error {
        FileSystemError::Store(store_error) => is_strict_read_authority_error(store_error),
        FileSystemError::ReceiptAuthorityUnavailable { .. }
        | FileSystemError::ReceiptAuthorityMissing { .. }
        | FileSystemError::ReceiptAuthorityStale { .. }
        | FileSystemError::ReceiptAuthoritySynthetic { .. }
        | FileSystemError::ReceiptAuthorityMalformedPolicy { .. }
        | FileSystemError::ReceiptAuthorityUnderWidth { .. }
        | FileSystemError::ReceiptAuthorityOverWidth { .. } => true,
        _ => false,
    };
    if is_content_authority_failure {
        FileSystemError::CorruptState {
            reason: "committed root content lacks current Pool placement authority",
        }
    } else {
        error
    }
}

fn is_candidate_local_store_io(error: &StoreError) -> bool {
    matches!(error, StoreError::Io { .. })
}

fn validate_superblock_format_compatibility(superblock: &SuperblockRecord) -> Result<()> {
    if superblock.format_version_min == 0
        || superblock.format_version_max == 0
        || superblock.format_version_min > superblock.format_version_max
    {
        return Err(FileSystemError::CorruptState {
            reason: "superblock contains an invalid format-version range",
        });
    }
    if CURRENT_FORMAT_VERSION < superblock.format_version_min
        || CURRENT_FORMAT_VERSION < superblock.format_version_max
    {
        return Err(FileSystemError::FormatVersionIncompatible {
            running_version: CURRENT_FORMAT_VERSION,
            filesystem_min: superblock.format_version_min,
            filesystem_max: superblock.format_version_max,
        });
    }
    Ok(())
}

fn retired_v0390_fixed_superblock_marker_present(store: &LocalObjectStore) -> Result<bool> {
    Ok(store
        .get(retired_v0390_fixed_superblock_object_key())?
        .is_some())
}

fn retired_v0390_fixed_superblock_error() -> FileSystemError {
    FileSystemError::CorruptState {
        reason: RETIRED_V0390_FIXED_SUPERBLOCK_REFUSAL_REASON,
    }
}

#[cfg(test)]
pub(crate) fn load_latest_committed_state(
    store: &mut LocalObjectStore,
    root_authentication_key: RootAuthenticationKey,
    policy: RecoveryPolicy,
) -> Result<Option<FileSystemState>> {
    let selection = select_latest_committed_root(store, root_authentication_key)?;
    finish_load_committed_state(store, selection, policy)
}

/// The offline diagnostic must report a bad highest quorum candidate,
/// even when ordinary raw recovery can materialize an older root.
pub(crate) fn load_committed_state_for_fsck(
    store: &mut LocalObjectStore,
    root_authentication_key: RootAuthenticationKey,
    policy: RecoveryPolicy,
) -> Result<Option<FileSystemState>> {
    let selection = select_committed_root_from_source(
        store, root_authentication_key, CandidateScope::Newest,
    )?;
    finish_load_committed_state(store, selection, policy)
}

fn finish_load_committed_state(
    store: &mut LocalObjectStore,
    selection: RootSelection,
    policy: RecoveryPolicy,
) -> Result<Option<FileSystemState>> {
    match selection.report.outcome {
        RecoveryProbeOutcome::SelectedCommittedRoot => {
            let mut state = selection.state.ok_or(FileSystemError::CorruptState {
                reason: "recovery selected a committed root without decoded state",
            })?;
            // After selecting the newest valid committed root, replay any
            // uncommitted intent log entries (fsynced data that survived
            // a crash but was never promoted to a transaction group commit).
            let since_tx = selection.report.selected_transaction_id.unwrap_or(0);
            if policy.allows_replay() {
                let log = IntentLog::load(store)?;
                check_crash_hook(CrashInjectionPoint::RecoveryBeforeReplay);
                if log.replay_is_needed(since_tx) {
                    let count = replay_uncommitted(&log, &mut state, store, since_tx)?;
                    check_crash_hook(CrashInjectionPoint::RecoveryAfterReplay);
                    if count > 0 {
                        eprintln!(
                            "recovery: replayed {count} uncommitted intent log entries after transaction {since_tx}"
                        );
                    }
                }
            } else {
                eprintln!(
                    "recovery: policy={} skips intent-log replay after tx {since_tx}",
                    policy.label(),
                );
            }
            Ok(Some(state))
        }
        RecoveryProbeOutcome::EmptyStore => {
            if retired_v0390_fixed_superblock_marker_present(store)? {
                Err(retired_v0390_fixed_superblock_error())
            } else {
                Ok(None)
            }
        }
        RecoveryProbeOutcome::ExplicitIntegrityOrMediaError => Err(FileSystemError::CorruptState {
            reason: "root slots exist but no valid committed root could be selected",
        }),
    }
}

/// Replay against a legacy raw root slot in fixture pools. Ordinary mounts
/// recover through their canonical typed dataset root.
#[cfg(test)]
pub(crate) fn load_latest_committed_state_pool(
    pool: &mut Pool,
    root_authentication_key: RootAuthenticationKey,
    policy: RecoveryPolicy,
) -> Result<Option<FileSystemState>> {
    let selection = select_latest_committed_root_from_source(pool, root_authentication_key)?;
    match selection.report.outcome {
        RecoveryProbeOutcome::SelectedCommittedRoot => {
            let mut state = selection.state.ok_or(FileSystemError::CorruptState {
                reason: "recovery selected a committed root without decoded state",
            })?;
            if !policy.allows_replay() {
                return Ok(Some(state));
            }
            let selected_root =
                selection
                    .selected_root
                    .as_ref()
                    .ok_or(FileSystemError::CorruptState {
                        reason: "recovery selected state without exact committed-root identity",
                    })?;
            let committed_base = IntentLogRootAnchor::from_committed_root_summary(selected_root);
            let since_tx = committed_base.transaction_id;
            let mut log = IntentLog::load(pool.raw_primary_store())?;
            if intent_log_requires_commit_after(&log, &committed_base) {
                check_crash_hook(CrashInjectionPoint::RecoveryBeforeReplay);
                let count = replay_uncommitted_with_pool(&log, &mut state, pool, &committed_base)?;
                check_crash_hook(CrashInjectionPoint::RecoveryAfterReplay);
                if count > 0 {
                    let transaction_id =
                        next_mounted_commit_transaction_id(state.generation, selected_root)?;
                    persist_state_with_pool_at_transaction(
                        pool,
                        &state,
                        transaction_id,
                        root_authentication_key,
                    )?;
                    let keyspace =
                        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
                    for inode_id in state.dirty_inodes.iter().copied() {
                        state.committed_inode_keys.insert(
                            inode_id,
                            keyspace.transaction_inode(transaction_id, inode_id),
                        );
                    }
                    for inode_id in state.dirty_dirs.iter().copied() {
                        state.committed_directory_keys.insert(
                            inode_id,
                            keyspace.transaction_directory(transaction_id, inode_id),
                        );
                    }
                    state.dirty_content.clear();
                    state.dirty_inodes.clear();
                    state.dirty_dirs.clear();
                    eprintln!(
                        "recovery: replayed {count} intent log entries through Pool authority after transaction {since_tx}"
                    );
                }
            }
            // A selected root at or beyond every remaining anchor already
            // contains those intents. Clearing after root publication is
            // retry-safe when a prior mount crashed between the two steps.
            if !log.is_empty() {
                log.clear(pool.raw_primary_store_mut())?;
            }
            Ok(Some(state))
        }
        RecoveryProbeOutcome::EmptyStore => {
            if retired_v0390_fixed_superblock_marker_present(pool.raw_primary_store())? {
                Err(retired_v0390_fixed_superblock_error())
            } else {
                Ok(None)
            }
        }
        RecoveryProbeOutcome::ExplicitIntegrityOrMediaError => Err(FileSystemError::CorruptState {
            reason: "root slots exist but no Pool-authorized committed root could be selected",
        }),
    }
}

/// Load only the authenticated filesystem root selected by the canonical
/// Pool root. Unreferenced root-slot candidates never participate in mounted
/// reopen authority.
pub(crate) fn load_canonical_committed_state(
    runtime: &PoolRuntime,
    root_authentication_key: RootAuthenticationKey,
) -> Result<(FileSystemState, RootCommitRecord)> {
    load_canonical_committed_state_for_dataset(
        runtime,
        tidefs_pool_runtime::ROOT_DATASET_ID,
        root_authentication_key,
    )
}

pub(crate) fn load_canonical_committed_state_for_dataset(
    runtime: &PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
) -> Result<(FileSystemState, RootCommitRecord)> {
    let bytes = runtime.load_dataset_root(dataset_id, DatasetRootKind::Filesystem)?;
    let root = decode_root_commit(&bytes)?;
    let mut state = load_state_from_transaction_pool_admitting_pending_device_lifecycle(
        runtime.pool(),
        dataset_id,
        &root,
        root_authentication_key,
    )?;
    state.set_inode_authority_dataset_id(*dataset_id.as_bytes());
    if let Some((base, coverage)) = runtime.pool().raw_primary_store()
        .filesystem_intent_authority(*dataset_id.as_bytes())
    {
        let auth = validate_root_authentication_record(&root, root_authentication_key)?;
        if auth.authentication_code.as_bytes32() != base && auth.intent_coverage.as_bytes32() != coverage {
            return Err(FileSystemError::CorruptState {
                reason: "selected filesystem root neither anchors nor covers the held intent prefix",
            });
        }
    }
    validate_selected_reservation(runtime, dataset_id, &state)?;
    Ok((state, root))
}

// A retained snapshot uses the grant in its own historical root. Compare
// against the Pool ledger only when opening the selected live root.
fn validate_selected_reservation(
    runtime: &PoolRuntime,
    id: DatasetId,
    state: &FileSystemState,
) -> Result<()> {
    if state.space_accounting.counters().reserved_bytes != runtime.filesystem_reserved_bytes(id) {
        return Err(FileSystemError::CorruptState {
            reason: "selected filesystem reservation disagrees with the canonical Pool ledger",
        });
    }
    Ok(())
}

pub(crate) fn recover_canonical_committed_state_for_dataset(
    runtime: &mut PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
    policy: RecoveryPolicy,
) -> Result<(FileSystemState, RootCommitRecord)> {
    let (mut state, mut root) =
        load_canonical_committed_state_for_dataset(runtime, dataset_id, root_authentication_key)?;
    if !policy.allows_replay() {
        return Ok((state, root));
    }
    let summary = root.summary();
    let committed_base = IntentLogRootAnchor::from_committed_root_summary(&summary);
    let raw = runtime.pool().raw_primary_store();
    let held = raw.filesystem_intent_authority(*dataset_id.as_bytes());
    let mut log = IntentLog::load_for_mounted_dataset(runtime.pool(), dataset_id)?;
    // A named filesystem's cut can be discovered while loading the Pool's
    // root dataset. Only admission of the named filesystem may finish it.
    if raw.pending_filesystem_intent_repair_dataset() == Some(*dataset_id.as_bytes()) {
        let auth = validate_root_authentication_record(&root, root_authentication_key)?;
        log.check_selected_raw_fold_before_repair(&state, runtime.pool(), &summary)?;
        runtime.pool_mut().raw_primary_store_mut().repair_authenticated_filesystem_intent(
            *dataset_id.as_bytes(), auth.authentication_code.as_bytes32(), auth.intent_coverage.as_bytes32(),
        )?;
    }
    if held.is_some() || intent_log_requires_commit_after(&log, &committed_base) {
        check_crash_hook(CrashInjectionPoint::RecoveryBeforeReplay);
        let (count, folded) = if held.is_some() {
            let folded = crate::intent_log::fold_selected_raw_intents(&log, &mut state, runtime.pool_mut(), &summary)?;
            (if folded.is_some() { log.len() as u64 } else { 0 }, folded)
        } else {
            (replay_uncommitted_with_pool(&log, &mut state, runtime.pool_mut(), &committed_base)?, None)
        };
        check_crash_hook(CrashInjectionPoint::RecoveryAfterReplay);
        if count > 0 {
            let transaction_id =
                next_mounted_commit_transaction_id(state.generation, &summary)?;
            let publication = if let Some(folded) = folded {
                crate::persistence::persist_state_with_runtime_at_transaction_and_snapshot_rewrites(
                    runtime,
                    &state,
                    crate::persistence::TransactionIdentity::FoldedRingSuccessor(transaction_id, folded),
                    root_authentication_key,
                    &BTreeMap::new(),
                    None,
                    None,
                    false,
                    crate::persistence::CheckpointPurpose::Ordinary,
                )?
            } else {
                persist_state_with_runtime_at_vacant_successor(runtime, &state, transaction_id, root_authentication_key)?
            };
            root = publication.root;
            state.record_sealed_metadata_writes(
                FilesystemObjectKeyspace::new(dataset_id),
                root.transaction_id,
                &publication.inode_writes,
                &publication.directory_write_ids,
                &publication.extent_map_write_ids,
                publication.extent_groups,
            );
            state.dirty_content.clear();
            state.dirty_inodes.clear();
            state.dirty_dirs.clear();
            eprintln!(
                "recovery: replayed {count} intent log entries through canonical Pool root after transaction {}",
                committed_base.transaction_id
            );
        }
    }
    if held.is_some() {
        let (_, selected) = load_canonical_committed_state_for_dataset(runtime, dataset_id, root_authentication_key)?;
        if selected != root {
            return Err(FileSystemError::CorruptState {
                reason: "mounted recovery cannot retire intents for a different root",
            });
        }
        log.clear_folded_prefix(runtime.pool_mut().raw_primary_store_mut(), &selected.summary())?;
    } else if !log.is_empty() {
        log.clear(runtime.pool_mut().raw_primary_store_mut())?;
    }
    Ok((state, root))
}

/// Exact target-repair transition that must be reconciled before a mounted
/// owner or carrier is published.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingReplicatedRepairReconciliation {
    pub(crate) object_key: ObjectKey,
    pub(crate) evidence: tidefs_local_object_store::pool::ReplicatedRepairReconciliationEvidence,
}

fn completed_replicated_repair_reconciliations(
    pool: &Pool,
) -> Result<Vec<PendingReplicatedRepairReconciliation>> {
    pool.replicated_repair_reconciliation_evidence_all(DeviceIoClass::Data)?
        .into_iter()
        .map(|(object_key, evidence)| {
            Ok(PendingReplicatedRepairReconciliation {
                object_key,
                evidence,
            })
        })
        .collect()
}

fn filter_replicated_repair_reconciliations(
    candidates: Vec<PendingReplicatedRepairReconciliation>,
    admitted: &BTreeSet<ObjectKey>,
) -> Vec<PendingReplicatedRepairReconciliation> {
    candidates
        .into_iter()
        .filter(|transition| admitted.contains(&transition.object_key))
        .collect()
}

/// Recover the canonical dataset while admitting an exact, durably evidenced
/// batch of target-only repair transitions for pre-owner reconciliation.
///
/// Ordinary recovery remains strict.  This exception is considered only when
/// the canonical root fails on one stale embedded receipt, no device-lifecycle
/// transition is active, the Pool proves the exact predecessor-to-current
/// target repair, and the same authenticated root contains that exact chunk
/// reference.  The caller must reconcile and republish the root before it
/// exposes a live owner or mounted carrier.
pub(crate) fn recover_canonical_committed_state_for_dataset_admitting_pending_replicated_repair(
    runtime: &mut PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
    policy: RecoveryPolicy,
) -> Result<(
    FileSystemState,
    RootCommitRecord,
    Vec<PendingReplicatedRepairReconciliation>,
)> {
    let device_lifecycle_active = runtime.pool().pending_device_removal_path()?.is_some()
        || runtime.pool().has_device_replacement_predecessor_resume();
    // Device lifecycle recovery owns predecessor-to-successor receipt
    // reconciliation while its durable label evidence is active. Do not ask
    // the mutually exclusive target-repair path to classify those receipt
    // transitions before the lifecycle-aware canonical root loader runs.
    let pending = if device_lifecycle_active {
        Vec::new()
    } else {
        runtime
            .pool()
            .pending_replicated_repair_recovery_evidence_all(DeviceIoClass::Data)?
    };
    if !pending.is_empty() {
        if !policy.allows_any_mutation() {
            return Err(FileSystemError::CorruptState {
                reason: "read-only open refuses an unfinished replicated repair transition",
            });
        }
        let intent_log =
            IntentLog::load_for_mounted_dataset(runtime.pool(), dataset_id)?;
        if !intent_log.is_empty() {
            return Err(FileSystemError::CorruptState {
                reason: "replicated repair recovery requires an empty dataset intent log before writeback",
            });
        }
        // Discovery is deliberately read-only. Authenticate the exact
        // predecessor root and its selected chunk reference before the
        // Pool may rewrite a target or converge any receipt copy.
        let bytes = runtime.load_dataset_root(dataset_id, DatasetRootKind::Filesystem)?;
        let root = decode_root_commit(&bytes)?;
        let completed_candidates = completed_replicated_repair_reconciliations(runtime.pool())?;
        let (_, _, admitted) = load_replicated_repair_recovery_root(
            runtime.pool(),
            dataset_id,
            &root,
            root_authentication_key,
            &pending,
            &completed_candidates,
            false,
        )?;
        if !pending
            .iter()
            .all(|transition| admitted.contains(&transition.predecessor_receipt.object_key))
        {
            return Err(FileSystemError::CorruptState {
                reason: "canonical root does not reference every unfinished replicated repair",
            });
        }
        let completed_referenced =
            filter_replicated_repair_reconciliations(completed_candidates, &admitted);
        let (predecessor_state, _, _) = load_replicated_repair_recovery_root(
            runtime.pool(),
            dataset_id,
            &root,
            root_authentication_key,
            &pending,
            &completed_referenced,
            true,
        )?;
        authenticate_pending_replicated_repair_retained_roots(
            runtime,
            dataset_id,
            &predecessor_state,
            root_authentication_key,
            &pending,
            &completed_referenced,
        )?;
        for transition in &pending {
            runtime
                .pool_mut()
                .complete_pending_replicated_repair_before_owner(DeviceIoClass::Data, transition)?;
            runtime.pool_mut().sync_all()?;
        }
    }
    match recover_canonical_committed_state_for_dataset(
        runtime,
        dataset_id,
        root_authentication_key,
        policy,
    ) {
        Ok((state, root)) => return Ok((state, root, Vec::new())),
        Err(error) => {
            if !matches!(error, FileSystemError::ReceiptAuthorityStale { .. }) {
                return Err(error);
            }
            if !policy.allows_any_mutation() || device_lifecycle_active {
                return Err(error);
            }
            let completed_candidates = completed_replicated_repair_reconciliations(runtime.pool())?;
            if completed_candidates.is_empty() {
                return Err(error);
            }

            let bytes = runtime.load_dataset_root(dataset_id, DatasetRootKind::Filesystem)?;
            let root = decode_root_commit(&bytes)?;
            let (_, _, admitted) = load_replicated_repair_recovery_root(
                runtime.pool(),
                dataset_id,
                &root,
                root_authentication_key,
                &[],
                &completed_candidates,
                false,
            )?;
            if admitted.is_empty() {
                return Err(error);
            }
            let reconciliations =
                filter_replicated_repair_reconciliations(completed_candidates, &admitted);
            let mut state = load_state_from_transaction_pool_for_replicated_repair_reconciliations_requiring_references(
                runtime.pool(),
                dataset_id,
                &root,
                root_authentication_key,
                &reconciliations,
            )?;
            state.set_inode_authority_dataset_id(*dataset_id.as_bytes());
            validate_selected_reservation(runtime, dataset_id, &state)?;
            Ok((state, root, reconciliations))
        }
    }
}

pub(crate) fn recovery_probe_pool(
    pool: &mut Pool,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RecoveryProbeReport> {
    recovery_probe_source(pool, root_authentication_key)
}

/// Validate the one canonical typed root that owns a named filesystem.
///
/// Named filesystems are not published through the root filesystem's slot
/// ring. Treating that ring as their recovery history can return a healthy
/// root report for the wrong filesystem, so the canonical Pool root is the
/// only candidate admitted here.
pub(crate) fn recovery_probe_canonical_dataset(
    runtime: &mut PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RecoveryProbeReport> {
    let (state, root) =
        load_canonical_committed_state_for_dataset(runtime, dataset_id, root_authentication_key)?;
    let mut report = RecoveryProbeReport::empty_with_replay_tail(
        runtime
            .pool()
            .raw_primary_store()
            .replay_report()
            .repaired_tail_bytes,
    );
    // This report has one canonical publication candidate rather than a slot
    // ring. Keep the existing counters truthful by reporting only that one
    // selected candidate.
    report.root_slot_count = 1;
    report.root_slot_records_seen = 1;
    report.root_slot_candidates_seen = 1;
    report.valid_committed_roots_seen = 1;
    report.selected_slot = Some(root.slot);
    report.selected_transaction_id = Some(root.transaction_id);
    report.selected_generation = Some(root.generation);
    report.selected_inode_count = Some(state.inodes.len() as u64);
    report.outcome = RecoveryProbeOutcome::SelectedCommittedRoot;
    Ok(report)
}

fn recovery_probe_source<S: CommittedRootRecoverySource>(
    source: &mut S,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RecoveryProbeReport> {
    let mut report =
        select_latest_committed_root_from_source(source, root_authentication_key)?.report;
    if report.outcome == RecoveryProbeOutcome::EmptyStore
        && retired_v0390_fixed_superblock_marker_present(source.raw_store())?
    {
        report.outcome = RecoveryProbeOutcome::ExplicitIntegrityOrMediaError;
    }
    Ok(report)
}

pub(crate) fn audit_recovery_pool(
    pool: &mut Pool,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RecoveryAuditReport> {
    Ok(audit_recovery_source_details(pool, root_authentication_key)?.report)
}

pub(crate) fn audit_recovery_canonical_dataset(
    runtime: &mut PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RecoveryAuditReport> {
    let (_state, root) =
        load_canonical_committed_state_for_dataset(runtime, dataset_id, root_authentication_key)?;
    let summary = root.summary();
    let mut report = RecoveryAuditReport::empty();
    report.root_slots_seen = 1;
    report.root_candidates_seen = 1;
    report.checked_transaction_manifests = u64::from(root.has_manifest());
    report.valid_committed_roots.push(summary.clone());
    report.selected_root = Some(summary);
    report.outcome = RecoveryAuditOutcome::SelectedCommittedRoot;
    Ok(report)
}

fn audit_recovery_source_details<S: CommittedRootRecoverySource>(
    source: &mut S,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RecoveryAuditDetails> {
    let scan = scan_quorum_root_candidates(source)?;
    if let Some(error) = scan.first_candidate_io_error {
        return Err(error);
    }
    let mut report = RecoveryAuditReport::empty();
    report.root_slots_seen = scan.root_slots_seen;
    report.root_candidates_seen = scan.root_candidate_locations_seen;
    report.invalid_root_candidates = scan.skipped_root_candidates;
    report.checked_transaction_manifests = scan.checked_transaction_manifests;

    let mut protected_slots = BTreeSet::new();
    let mut validated_roots = Vec::new();
    let mut quorum_candidates = Vec::new();

    for (_transaction_id, candidates) in scan.roots_by_transaction.into_iter().rev() {
        quorum_candidates.extend(candidates.iter().cloned());
        if candidates
            .first()
            .is_some_and(|candidate| protected_slots.contains(&candidate.root.slot))
        {
            continue;
        }

        let mut validated_for_transaction = Vec::new();
        for candidate in candidates {
            match source.load_committed_state(
                &candidate.root,
                &candidate.supporting_store_indices,
                root_authentication_key,
            ) {
                Ok(state) => {
                    validated_for_transaction.push(ValidatedCommittedRoot { candidate, state })
                }
                Err(err) if is_skippable_recovery_error(&err) => {
                    report.invalid_root_candidates =
                        report.invalid_root_candidates.saturating_add(1);
                }
                Err(err) => return Err(err),
            }
        }
        if validated_for_transaction.len() > 1 {
            return Err(FileSystemError::CorruptState {
                reason: "conflicting authenticated committed roots share a transaction id",
            });
        }
        if let Some(validated) = validated_for_transaction.pop() {
            let summary = validated.candidate.root.summary();
            protected_slots.insert(validated.candidate.root.slot);
            if report.selected_root.is_none() {
                report.selected_root = Some(summary.clone());
            }
            report.valid_committed_roots.push(summary);
            validated_roots.push(validated);
        }
    }

    if report.selected_root.is_some() {
        report.outcome = RecoveryAuditOutcome::SelectedCommittedRoot;
    } else if report.root_slots_seen > 0
        || retired_v0390_fixed_superblock_marker_present(source.raw_store())?
    {
        report.outcome = RecoveryAuditOutcome::ExplicitIntegrityOrMediaError;
    }
    Ok(RecoveryAuditDetails {
        report,
        validated_roots,
        quorum_candidates,
    })
}

pub(crate) fn verify_online_pool(
    pool: &mut Pool,
    root_authentication_key: RootAuthenticationKey,
) -> Result<OnlineVerifierReport> {
    verify_online_source(pool, root_authentication_key)
}

/// The authenticated selected root and the exact namespace it covers.
pub(crate) struct VerifiedCanonicalDatasetRoots {
    pub(crate) state: FileSystemState,
    pub(crate) root: RootCommitRecord,
    mount_invariant: MountInvariantReport,
    verified_snapshot_roots: u64,
}

/// Check the current and retained roots without choosing a payload scan policy.
pub(crate) fn verify_canonical_dataset_roots(
    runtime: &PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
) -> Result<VerifiedCanonicalDatasetRoots> {
    let (state, root) =
        load_canonical_committed_state_for_dataset(runtime, dataset_id, root_authentication_key)?;
    if !root.has_manifest() {
        return Err(FileSystemError::CorruptState {
            reason: "online verifier requires a manifest-backed canonical dataset root",
        });
    }
    if root.root_authentication.is_none() {
        return Err(FileSystemError::CorruptState {
            reason: "online verifier requires an authenticated canonical dataset root",
        });
    }

    let mount_invariant = mount_invariant_report_from_state(&state)?;
    let verified_snapshot_roots = online_verifier_snapshot_roots_pool_for_dataset(
        runtime.pool(),
        &root,
        &state,
        dataset_id,
        root_authentication_key,
    )?;
    Ok(VerifiedCanonicalDatasetRoots {
        state,
        root,
        mount_invariant,
        verified_snapshot_roots,
    })
}

pub(crate) fn verify_online_canonical_dataset(
    runtime: &mut PoolRuntime,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
) -> Result<OnlineVerifierReport> {
    let VerifiedCanonicalDatasetRoots {
        state,
        root,
        mount_invariant,
        verified_snapshot_roots,
    } = verify_canonical_dataset_roots(runtime, dataset_id, root_authentication_key)?;
    let (checked_content_objects, checked_content_chunks) =
        online_verifier_content_counts_pool_for_dataset(runtime.pool(), &state, dataset_id)?;
    let root_report = OnlineVerifierRootReport {
        root: root.summary(),
        mount_invariant,
        snapshot_catalog_entries: state.snapshots.len(),
        verified_snapshot_roots,
        checked_manifest_entries: root.manifest_entry_count,
        checked_content_objects,
        checked_content_chunks,
    };

    let mut report = OnlineVerifierReport::empty();
    report.root_slot_count = 1;
    report.root_slots_seen = 1;
    report.root_slot_records_seen = 1;
    report.root_candidates_seen = 1;
    report.checked_transaction_manifests = 1;
    report.checked_content_objects = checked_content_objects;
    report.checked_content_chunks = checked_content_chunks;
    report.verified_snapshot_roots = verified_snapshot_roots;
    report.selected_root = Some(root_report.root.clone());
    report.verified_committed_roots.push(root_report);
    report.outcome = OnlineVerifierOutcome::Clean;
    Ok(report)
}

fn verify_online_source<S: CommittedRootRecoverySource>(
    source: &mut S,
    root_authentication_key: RootAuthenticationKey,
) -> Result<OnlineVerifierReport> {
    let mut report = OnlineVerifierReport::empty();
    let mut selected: Option<CommittedRootSummary> = None;

    for slot in 0..FILESYSTEM_ROOT_SLOT_COUNT {
        let slot_key = root_slot_object_key(slot);
        let locations = source.raw_store().version_locations_of(slot_key);
        if locations.is_empty() {
            continue;
        }
        let mut slot_issues = Vec::new();
        let mut slot_verified = false;
        report.root_slots_seen = report.root_slots_seen.saturating_add(1);
        report.root_slot_records_seen = report
            .root_slot_records_seen
            .saturating_add(locations.len() as u64);

        for location in locations.into_iter().rev() {
            report.root_candidates_seen = report.root_candidates_seen.saturating_add(1);
            let bytes = match source.raw_store().get_at_location(location) {
                Ok(bytes) => bytes,
                Err(err) => {
                    report.invalid_root_candidates =
                        report.invalid_root_candidates.saturating_add(1);
                    slot_issues.push(online_verifier_issue(
                        OnlineVerifierIssueKind::RootSlotRead,
                        Some(slot),
                        Some(location),
                        None,
                        format!("could not read root-slot candidate: {err}"),
                    ));
                    continue;
                }
            };
            let root = match decode_root_commit(&bytes) {
                Ok(root) => root,
                Err(err) => {
                    report.invalid_root_candidates =
                        report.invalid_root_candidates.saturating_add(1);
                    slot_issues.push(online_verifier_issue(
                        OnlineVerifierIssueKind::RootCommitDecode,
                        Some(slot),
                        Some(location),
                        None,
                        err.to_string(),
                    ));
                    continue;
                }
            };
            if root.slot != slot || root.transaction_id < ROOT_COMMIT_MIN_TRANSACTION_ID {
                report.invalid_root_candidates = report.invalid_root_candidates.saturating_add(1);
                slot_issues.push(online_verifier_issue(
                    OnlineVerifierIssueKind::RootCommitIdentity,
                    Some(slot),
                    Some(location),
                    Some(&root),
                    "root commit slot or transaction id does not match the root-slot ring",
                ));
                continue;
            }

            match online_verifier_root_report_source(source, &root, root_authentication_key) {
                Ok(root_report) => {
                    if selected
                        .as_ref()
                        .map(|current| root_report.root.transaction_id > current.transaction_id)
                        .unwrap_or(true)
                    {
                        selected = Some(root_report.root.clone());
                    }
                    report.checked_transaction_manifests = report
                        .checked_transaction_manifests
                        .saturating_add(if root.has_manifest() { 1 } else { 0 });
                    report.checked_content_objects = report
                        .checked_content_objects
                        .saturating_add(root_report.checked_content_objects);
                    report.checked_content_chunks = report
                        .checked_content_chunks
                        .saturating_add(root_report.checked_content_chunks);
                    report.verified_snapshot_roots = report
                        .verified_snapshot_roots
                        .saturating_add(root_report.verified_snapshot_roots);
                    report.verified_committed_roots.push(root_report);
                    for mut issue in slot_issues.drain(..) {
                        if matches!(
                            issue.kind,
                            OnlineVerifierIssueKind::RootCommitValidation
                                | OnlineVerifierIssueKind::SnapshotRootValidation
                        ) {
                            issue.reason = format!(
                                "newer committed root failed validation before fallback root was selected: {}",
                                issue.reason
                            );
                        } else {
                            issue.severity = OnlineVerifierIssueSeverity::Warning;
                            issue.reason = format!(
                                "stale same-slot root candidate ignored after validating fallback root: {}",
                                issue.reason
                            );
                        }
                        report.issues.push(issue);
                    }
                    slot_verified = true;
                    // Only validate the latest (most recent) root commit per slot.
                    // Older overwritten entries are stale; their superblocks may
                    // have been cleaned up by segment rotation.
                    break;
                }
                Err(err) => {
                    report.invalid_root_candidates =
                        report.invalid_root_candidates.saturating_add(1);
                    let kind = if matches!(&err, FileSystemError::SnapshotNotFound { .. }) {
                        OnlineVerifierIssueKind::SnapshotRootValidation
                    } else {
                        OnlineVerifierIssueKind::RootCommitValidation
                    };
                    slot_issues.push(online_verifier_issue(
                        kind,
                        Some(slot),
                        Some(location),
                        Some(&root),
                        err.to_string(),
                    ));
                }
            }
        }
        if !slot_verified {
            report.issues.extend(slot_issues);
        }
    }

    if selected.is_none()
        && report.root_slot_records_seen == 0
        && retired_v0390_fixed_superblock_marker_present(source.raw_store())?
    {
        report.issues.push(online_verifier_issue(
            OnlineVerifierIssueKind::RootCommitValidation,
            None,
            None,
            None,
            RETIRED_V0390_FIXED_SUPERBLOCK_REFUSAL_REASON,
        ));
    }

    let has_error_issue = report
        .issues
        .iter()
        .any(|issue| issue.severity == OnlineVerifierIssueSeverity::Error);
    report.selected_root = selected;
    report.outcome = if has_error_issue {
        OnlineVerifierOutcome::IssuesFound
    } else if report.root_slot_records_seen == 0 {
        OnlineVerifierOutcome::EmptyStore
    } else {
        OnlineVerifierOutcome::Clean
    };
    Ok(report)
}

fn online_verifier_root_report_source<S: CommittedRootRecoverySource>(
    source: &mut S,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<OnlineVerifierRootReport> {
    if !root.has_manifest() {
        return Err(FileSystemError::CorruptState {
            reason: "online verifier requires manifest-backed committed roots",
        });
    }
    if root.root_authentication.is_none() {
        return Err(FileSystemError::CorruptState {
            reason: "online verifier requires authenticated committed roots",
        });
    }
    let state = source.load_online_verifier_state(root, root_authentication_key)?;
    let mount_invariant = mount_invariant_report_from_state(&state)?;
    let (checked_content_objects, checked_content_chunks) =
        source.online_verifier_content_counts(&state)?;
    let verified_snapshot_roots =
        online_verifier_snapshot_roots_source(source, root, &state, root_authentication_key)?;
    Ok(OnlineVerifierRootReport {
        root: root.summary(),
        mount_invariant,
        snapshot_catalog_entries: state.snapshots.len(),
        verified_snapshot_roots,
        checked_manifest_entries: root.manifest_entry_count,
        checked_content_objects,
        checked_content_chunks,
    })
}

pub fn online_verifier_content_counts(
    store: &LocalObjectStore,
    state: &FileSystemState,
) -> Result<(u64, u64)> {
    let mut checked_content_objects = 0_u64;
    let mut checked_content_chunks = 0_u64;
    for inode in state.inodes.values() {
        if inode.is_file_like() {
            let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
            if inode.size == 0 && !store.contains_key(content_key) {
                continue;
            }
            let layout = read_content_layout_from_store(store, inode.inode_id, inode)?;
            let _ = read_content_from_store(store, inode.inode_id, inode, None)?;
            checked_content_objects = checked_content_objects.saturating_add(1);
            if let ContentLayout::Chunked(manifest) = layout {
                checked_content_chunks =
                    checked_content_chunks.saturating_add(manifest.chunks.len() as u64);
            }
        }
    }
    Ok((checked_content_objects, checked_content_chunks))
}

fn online_verifier_content_counts_pool(pool: &Pool, state: &FileSystemState) -> Result<(u64, u64)> {
    online_verifier_content_counts_pool_for_dataset(
        pool,
        state,
        tidefs_pool_runtime::ROOT_DATASET_ID,
    )
}

fn online_verifier_content_counts_pool_for_dataset(
    pool: &Pool,
    state: &FileSystemState,
    dataset_id: DatasetId,
) -> Result<(u64, u64)> {
    let reader = MountedContentReadAuthority::for_dataset(pool, dataset_id);
    let mut checked_content_objects = 0_u64;
    let mut checked_content_chunks = 0_u64;
    for inode in state.inodes.values() {
        if !inode.is_file_like() {
            continue;
        }
        let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
        if inode.size == 0 && reader.read_current_object(content_key)?.is_none() {
            continue;
        }
        let layout = reader.read_layout(inode.inode_id, inode)?;
        let _ = reader.read_all(inode.inode_id, inode)?;
        checked_content_objects = checked_content_objects.saturating_add(1);
        if let ContentLayout::Chunked(manifest) = layout {
            checked_content_chunks =
                checked_content_chunks.saturating_add(manifest.chunks.len() as u64);
        }
    }
    Ok((checked_content_objects, checked_content_chunks))
}

fn online_verifier_snapshot_roots_pool_for_dataset(
    pool: &Pool,
    current_root: &RootCommitRecord,
    state: &FileSystemState,
    dataset_id: DatasetId,
    root_authentication_key: RootAuthenticationKey,
) -> Result<u64> {
    let mut verified = 0_u64;
    for snapshot in state.snapshots.values() {
        if !crate::snapshot::snapshot_record_retains_data(snapshot) {
            continue;
        }
        if snapshot.root.transaction_id >= current_root.transaction_id {
            return Err(FileSystemError::CorruptState {
                reason:
                    "online verifier found a snapshot root at or after the canonical dataset root",
            });
        }
        let root = root_commit_from_summary(&snapshot.root);
        let _state = load_state_from_transaction_pool_for_dataset(
            pool,
            dataset_id,
            &root,
            root_authentication_key,
        )?;
        verified = verified.saturating_add(1);
    }
    Ok(verified)
}

pub fn inspect_filesystem_content_objects_store(
    store: &mut LocalObjectStore,
    root_authentication_key: RootAuthenticationKey,
    pool: Option<&Pool>,
) -> Result<FilesystemContentInspectionReport> {
    let mut report = FilesystemContentInspectionReport::empty();
    let Some((selected_root, state)) =
        load_newest_content_inspection_state(store, root_authentication_key)?
    else {
        return Ok(report);
    };
    report.selected_root = Some(selected_root);

    for inode in state.inodes.values() {
        if !inode.is_file_like() {
            continue;
        }
        report.file_like_inodes = report.file_like_inodes.saturating_add(1);
        inspect_inode_content_objects(store, inode, &mut report, pool)?;
    }
    Ok(report)
}

fn load_newest_content_inspection_state(
    store: &mut LocalObjectStore,
    root_authentication_key: RootAuthenticationKey,
) -> Result<Option<(CommittedRootSummary, FileSystemState)>> {
    let mut best: Option<(CommittedRootSummary, FileSystemState)> = None;

    for slot in 0..FILESYSTEM_ROOT_SLOT_COUNT {
        let slot_key = root_slot_object_key(slot);
        let locations = store.version_locations_of(slot_key);
        if locations.is_empty() {
            continue;
        }

        for location in locations.into_iter().rev() {
            let bytes = match store.get_at_location(location) {
                Ok(bytes) => bytes,
                Err(err) if is_skippable_store_error(&err) => continue,
                Err(err) => return Err(FileSystemError::from(err)),
            };
            let root = match decode_root_commit(&bytes) {
                Ok(root) => root,
                Err(_) => continue,
            };
            if root.slot != slot || root.transaction_id < ROOT_COMMIT_MIN_TRANSACTION_ID {
                continue;
            }
            let state = match load_state_from_transaction_for_content_inspection(
                store,
                &root,
                root_authentication_key,
            ) {
                Ok(state) => state,
                Err(err) if is_skippable_recovery_error(&err) => continue,
                Err(err) => return Err(err),
            };
            let summary = root.summary();
            if best
                .as_ref()
                .is_none_or(|(current, _)| summary.transaction_id > current.transaction_id)
            {
                best = Some((summary, state));
            }
            break;
        }
    }

    Ok(best)
}

fn inspect_inode_content_objects(
    store: &LocalObjectStore,
    inode: &InodeRecord,
    report: &mut FilesystemContentInspectionReport,
    pool: Option<&Pool>,
) -> Result<()> {
    let content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let content_bytes = store.get(content_key)?;
    let missing = content_bytes.is_none();
    if missing && inode.size == 0 {
        return Ok(());
    }
    let zero_length_record = content_bytes
        .as_ref()
        .map(|bytes| bytes.is_empty())
        .unwrap_or(false);
    if missing {
        report.observe(FilesystemContentObjectRef {
            kind: FilesystemContentObjectKind::InlineContent,
            inode_id: inode.inode_id,
            data_version: inode.data_version,
            chunk_index: None,
            key: content_key,
            expected_logical_len: Some(inode.size),
            observed_logical_len: None,
            observed_encoded_len: None,
            missing,
            zero_length_record,
            missing_receipt: false,
            receipt_mismatch: false,
            malformed_reason: None,
        });
        return Ok(());
    }

    match read_content_layout_from_store(store, inode.inode_id, inode) {
        Ok(ContentLayout::Inline(content)) => {
            report.observe(FilesystemContentObjectRef {
                kind: FilesystemContentObjectKind::InlineContent,
                inode_id: inode.inode_id,
                data_version: inode.data_version,
                chunk_index: None,
                key: content_key,
                expected_logical_len: Some(inode.size),
                observed_logical_len: Some(content.bytes.len() as u64),
                observed_encoded_len: content_bytes.as_ref().map(|bytes| bytes.len() as u64),
                missing,
                zero_length_record,
                missing_receipt: false,
                receipt_mismatch: false,
                malformed_reason: None,
            });
        }
        Ok(ContentLayout::Chunked(manifest)) => {
            report.observe(FilesystemContentObjectRef {
                kind: FilesystemContentObjectKind::ContentManifest,
                inode_id: inode.inode_id,
                data_version: inode.data_version,
                chunk_index: None,
                key: content_key,
                expected_logical_len: Some(inode.size),
                observed_logical_len: Some(manifest.file_size),
                observed_encoded_len: content_bytes.as_ref().map(|bytes| bytes.len() as u64),
                missing,
                zero_length_record,
                missing_receipt: false,
                receipt_mismatch: false,
                malformed_reason: None,
            });
            for chunk_ref in &manifest.chunks {
                if chunk_ref.is_hole() {
                    continue;
                }
                inspect_chunk_object(store, inode, chunk_ref, report, pool)?;
            }
        }
        Err(err) => {
            report.observe(FilesystemContentObjectRef {
                kind: FilesystemContentObjectKind::InlineContent,
                inode_id: inode.inode_id,
                data_version: inode.data_version,
                chunk_index: None,
                key: content_key,
                expected_logical_len: Some(inode.size),
                observed_logical_len: None,
                observed_encoded_len: content_bytes.as_ref().map(|bytes| bytes.len() as u64),
                missing,
                zero_length_record,
                missing_receipt: false,
                receipt_mismatch: false,
                malformed_reason: Some(err.to_string()),
            });
        }
    }
    Ok(())
}

fn inspect_chunk_object(
    store: &LocalObjectStore,
    inode: &InodeRecord,
    chunk_ref: &ContentChunkRef,
    report: &mut FilesystemContentInspectionReport,
    pool: Option<&Pool>,
) -> Result<()> {
    let key = content_chunk_object_key_for_version(
        inode.inode_id,
        chunk_ref.data_version,
        chunk_ref.chunk_index,
    );
    let bytes = store.get(key)?;
    let missing = bytes.is_none();
    let zero_length_record = bytes
        .as_ref()
        .map(|bytes| bytes.is_empty())
        .unwrap_or(false);
    let (observed_logical_len, malformed_reason) = match bytes.as_deref() {
        None => (None, None),
        Some(raw) if is_dedup_redirect(raw) => match decode_dedup_redirect(raw) {
            Ok(_) => (Some(chunk_ref.len as u64), None),
            Err(err) => (None, Some(err.to_string())),
        },
        Some(raw) => match decode_content_chunk(raw) {
            Ok(chunk) => (Some(chunk.bytes.len() as u64), None),
            Err(err) => (None, Some(err.to_string())),
        },
    };
    report.observe(FilesystemContentObjectRef {
        kind: FilesystemContentObjectKind::ContentChunk,
        inode_id: inode.inode_id,
        data_version: chunk_ref.data_version,
        chunk_index: Some(chunk_ref.chunk_index),
        key,
        expected_logical_len: Some(chunk_ref.len as u64),
        observed_logical_len,
        observed_encoded_len: bytes.as_ref().map(|bytes| bytes.len() as u64),
        missing,
        zero_length_record,
        missing_receipt: !chunk_ref.is_hole() && chunk_ref.placement_receipt_generation == 0,
        receipt_mismatch: false,
        malformed_reason,
    });

    // Validate stored receipt generation against pool when pool is available.
    // Uses chunk_receipt_is_durable from allocation.rs for authoritative
    // receipt-authority gating: hole chunks and zero-generation (pre-v6)
    // chunks return durable-trivial, while non-zero chunks must match the
    // pool's current durable receipt.
    if let Some(pool) = pool {
        if !crate::allocation::chunk_receipt_is_durable(pool, chunk_ref, key) {
            if let Some(last) = report.referenced_objects.last_mut() {
                if !last.receipt_mismatch {
                    last.receipt_mismatch = true;
                    report.receipt_mismatches = report.receipt_mismatches.saturating_add(1);
                }
            }
        }
    }

    Ok(())
}

fn online_verifier_snapshot_roots_source<S: CommittedRootRecoverySource>(
    source: &mut S,
    current_root: &RootCommitRecord,
    state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
) -> Result<u64> {
    let mut verified = 0_u64;
    for snapshot in state.snapshots.values() {
        if snapshot.root.transaction_id >= current_root.transaction_id {
            return Err(FileSystemError::CorruptState {
                reason: "online verifier found a snapshot root at or after the current root",
            });
        }
        let _locations = root_slot_locations_for_summary(source.raw_store(), &snapshot.root)?;
        let root = root_commit_from_summary(&snapshot.root);
        let _state = source.load_online_verifier_state(&root, root_authentication_key)?;
        verified = verified.saturating_add(1);
    }
    Ok(verified)
}

pub fn online_verifier_issue(
    kind: OnlineVerifierIssueKind,
    slot: Option<u64>,
    location: Option<ObjectLocation>,
    root: Option<&RootCommitRecord>,
    reason: impl Into<String>,
) -> OnlineVerifierIssue {
    OnlineVerifierIssue {
        severity: OnlineVerifierIssueSeverity::Error,
        kind,
        slot,
        location,
        transaction_id: root.map(|root| root.transaction_id),
        generation: root.map(|root| root.generation),
        reason: reason.into(),
    }
}

pub(crate) fn plan_root_retention_pool(
    pool: &mut Pool,
    policy: RootRetentionPolicy,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RootRetentionPlan> {
    plan_root_retention_source(pool, policy, root_authentication_key)
}

pub(crate) fn extend_root_retention_plan_with_canonical_roots(
    runtime: &mut PoolRuntime,
    mut plan: RootRetentionPlan,
    current_root: &CommittedRootSummary,
    state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RootRetentionPlan> {
    let mut protected_keys: BTreeSet<ObjectKey> =
        plan.protected_object_keys.iter().copied().collect();
    protected_keys.extend(runtime.canonical_root_object_keys()?);
    protected_keys.extend(canonical_filesystem_dataset_object_keys(
        runtime,
        root_authentication_key,
    )?);

    // The unqualified committed-root count describes the canonical root
    // filesystem. Named filesystems are protected through their typed roots
    // above, without mixing equal transaction summaries from different
    // dataset keyspaces into this field. Derive the root count even when a
    // named filesystem is the caller, so maintenance admission is independent
    // of which canonical dataset happens to be mounted.
    let loaded_root_state;
    let (root_state, root_summary) = if state.dataset_id() == tidefs_pool_runtime::ROOT_DATASET_ID {
        (state, current_root.clone())
    } else {
        let (loaded, root) = load_canonical_committed_state_for_dataset(
            runtime,
            tidefs_pool_runtime::ROOT_DATASET_ID,
            root_authentication_key,
        )?;
        loaded_root_state = loaded;
        (&loaded_root_state, root.summary())
    };
    let mut canonical_roots = vec![root_summary];
    for summary in snapshot_retained_roots(root_state) {
        if !canonical_roots.contains(&summary) {
            canonical_roots.push(summary);
        }
    }
    for summary in canonical_roots {
        if !plan.protected_committed_roots.contains(&summary) {
            plan.protected_committed_roots.push(summary);
        }
    }
    plan.retention_debt.valid_committed_roots_available = plan.protected_committed_roots.len();
    plan.retention_debt.missing_committed_roots = plan
        .retention_debt
        .policy_required_committed_roots
        .saturating_sub(plan.retention_debt.valid_committed_roots_available);
    plan.protected_object_keys = protected_keys.iter().copied().collect();
    plan.reclaimable_live_object_keys = runtime
        .pool()
        .raw_primary_store()
        .list_keys()
        .into_iter()
        .filter(|key| !protected_keys.contains(key))
        .collect();
    Ok(plan)
}

/// Protect the complete object graph and durable maintenance state of every
/// live filesystem dataset selected by the canonical Pool root.
pub(crate) fn canonical_filesystem_dataset_object_keys(
    runtime: &mut PoolRuntime,
    root_authentication_key: RootAuthenticationKey,
) -> Result<BTreeSet<ObjectKey>> {
    let filesystem_ids: Vec<DatasetId> = runtime
        .dataset_catalog()
        .list_all()
        .into_iter()
        .filter_map(
            |(_path, dataset_id, dataset_type, _txg, _flags, lifecycle_state)| {
                (dataset_type == DatasetType::Filesystem && lifecycle_state.to_u8() == 0)
                    .then_some(dataset_id)
            },
        )
        .collect();
    let mut keys = BTreeSet::new();

    for dataset_id in filesystem_ids {
        let (state, root) = load_canonical_committed_state_for_dataset(
            runtime,
            dataset_id,
            root_authentication_key,
        )?;
        let keyspace = FilesystemObjectKeyspace::new(dataset_id);
        let mut roots = vec![root.summary()];
        for summary in snapshot_retained_roots(&state) {
            if !roots.contains(&summary) {
                roots.push(summary);
            }
        }
        for summary in roots {
            keys.extend(pool_object_keys_for_committed_root_summary_in_keyspace(
                runtime.pool(),
                &summary,
                root_authentication_key,
                keyspace,
            )?);
        }

        crate::reclaim_persistence::protect_pages(runtime, keyspace, &mut keys)?;
        keys.insert(keyspace.scope(crate::quota::quota_table_object_key()));
        keys.insert(keyspace.orphan_index());

        let feature_roots_key = keyspace.feature_flags_roots();
        keys.insert(feature_roots_key);
        if let Some(roots) = crate::read_feature_flags_root_record(runtime.pool(), feature_roots_key)? {
            for root in [roots.compat_root, roots.ro_compat_root, roots.incompat_root] {
                if let Some(root) = root.required() {
                    keys.insert(ObjectKey::from_bytes32(root.as_bytes()));
                }
            }
        }

        let intent_log =
            IntentLog::load_for_mounted_dataset(runtime.pool(), dataset_id)?;
        keys.extend(intent_log.durable_object_keys());
    }

    Ok(keys)
}

fn pool_object_keys_for_committed_root_summary_in_keyspace(
    pool: &Pool,
    summary: &CommittedRootSummary,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
) -> Result<BTreeSet<ObjectKey>> {
    let root = root_commit_from_summary(summary);
    let candidate =
        read_pool_transaction_candidate_objects(pool, &root, root_authentication_key, keyspace)?;
    let mut keys = BTreeSet::new();
    keys.insert(keyspace.transaction_superblock(root.transaction_id));
    keys.insert(keyspace.transaction_manifest(root.transaction_id));
    keys.extend(candidate.manifest_page_keys);
    keys.extend(
        candidate
            .manifest
            .entries
            .iter()
            .map(|entry| entry.object_key),
    );

    for entry in &candidate.manifest.entries {
        if let Some(dependencies) = pool_retained_chunk_dependencies(pool, keyspace, entry)? {
            keys.extend(dependencies);
        }
    }

    Ok(keys)
}

fn pool_retained_chunk_dependencies(
    pool: &Pool,
    keyspace: FilesystemObjectKeyspace,
    entry: &TransactionManifestEntry,
) -> Result<Option<[ObjectKey; 2]>> {
    if entry.role != TransactionManifestObjectRole::VersionedContentChunk {
        return Ok(None);
    }
    let chunk_bytes = pool
        .get_with_current_receipt(DeviceIoClass::Data, entry.object_key)?
        .ok_or(FileSystemError::CorruptState {
            reason: "canonical retention found a missing receipt-backed content chunk",
        })?
        .0;
    if checksum64(&chunk_bytes) != entry.checksum {
        return Err(FileSystemError::CorruptState {
            reason: "canonical retention content chunk checksum mismatch",
        });
    }
    if !is_dedup_redirect(&chunk_bytes) {
        return Ok(None);
    }
    let canonical_key = keyspace.scope(decode_dedup_redirect(&chunk_bytes)?);
    let canonical_bytes = pool
        .get_with_current_receipt(DeviceIoClass::Data, canonical_key)?
        .ok_or(FileSystemError::CorruptState {
            reason: "canonical retention found a missing receipt-backed dedup object",
        })?
        .0;
    let canonical_chunk = decode_content_chunk(&canonical_bytes)?;
    let fingerprint = compute_content_fingerprint(&canonical_chunk.bytes);
    if keyspace.content_dedup(&fingerprint) != canonical_key {
        return Err(FileSystemError::CorruptState {
            reason: "canonical retention dedup object identity mismatch",
        });
    }
    Ok(Some([
        canonical_key,
        keyspace.content_dedup_refcount(&fingerprint),
    ]))
}

/// Work already checked for exactly these manifest bytes and receipt-backed
/// objects. Root changes do not grant deletion authority: a new walk must
/// authenticate the new manifest and enumerate all of its current edges.
#[derive(Debug, Default)]
pub(crate) struct ReclaimEntryEvidence {
    entries: HashMap<ObjectKey, CheckedReclaimEntry>,
}

#[derive(Debug)]
struct CheckedReclaimEntry {
    keyspace: FilesystemObjectKeyspace,
    role: TransactionManifestObjectRole,
    checksum: IntegrityDigest64,
    identity: RawProtectionIdentity,
    dedup: Option<([ObjectKey; 2], RawProtectionIdentity)>,
}

impl ReclaimEntryEvidence {
    const MAX_ENTRIES: usize = 65_536;

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    fn entry_class(role: TransactionManifestObjectRole) -> Option<DeviceIoClass> {
        match role {
            TransactionManifestObjectRole::TransactionInode
            | TransactionManifestObjectRole::TransactionDirectory
            | TransactionManifestObjectRole::DirectoryPage
            | TransactionManifestObjectRole::TransactionSnapshotCatalogEntry
            | TransactionManifestObjectRole::TransactionExtentMap => Some(DeviceIoClass::Metadata),
            TransactionManifestObjectRole::VersionedContentChunk => Some(DeviceIoClass::Data),
            // Superblock role/key matching must consult the root of this walk.
            _ => None,
        }
    }

    pub(crate) fn record_sealed_metadata(
        &mut self,
        pool: &Pool,
        keyspace: FilesystemObjectKeyspace,
        entries: impl IntoIterator<Item = TransactionManifestEntry>,
    ) {
        for entry in entries {
            if Self::entry_class(entry.role) != Some(DeviceIoClass::Metadata) {
                continue;
            }
            if let Some(identity) = pool.raw_protection_identity(DeviceIoClass::Metadata, entry.object_key) {
                self.remember(keyspace, &entry, identity, None);
            }
        }
    }

    fn remember(
        &mut self,
        keyspace: FilesystemObjectKeyspace,
        entry: &TransactionManifestEntry,
        identity: RawProtectionIdentity,
        dedup: Option<([ObjectKey; 2], RawProtectionIdentity)>,
    ) {
        // Stop caching new edges when full rather than flushing all stable
        // evidence partway through every large-root walk. Misses stay strict.
        if self.entries.len() >= Self::MAX_ENTRIES && !self.entries.contains_key(&entry.object_key) {
            return;
        }
        self.entries.insert(entry.object_key, CheckedReclaimEntry {
            keyspace, role: entry.role, checksum: entry.checksum, identity, dedup,
        });
    }

    fn observe(
        &mut self,
        pool: &Pool,
        entry: &TransactionManifestEntry,
        root: &RootCommitRecord,
        keyspace: FilesystemObjectKeyspace,
        strict_checks: &mut usize,
    ) -> Result<Option<Option<[ObjectKey; 2]>>> {
        let identity = Self::entry_class(entry.role)
            .filter(|_| entry.object_key != keyspace.transaction_superblock(root.transaction_id))
            .and_then(|class| pool.raw_protection_identity(class, entry.object_key));
        if let Some(identity) = &identity {
            if let Some(prior) = self.entries.get(&entry.object_key) {
                if prior.keyspace == keyspace
                    && prior.role == entry.role
                    && prior.checksum == entry.checksum
                    && prior.identity == *identity
                    && prior.dedup.as_ref().is_none_or(|(keys, canonical)| {
                        pool.raw_protection_identity(DeviceIoClass::Data, keys[0]).as_ref() == Some(canonical)
                    })
                {
                    return Ok(Some(prior.dedup.as_ref().map(|(keys, _)| *keys)));
                }
            }
        }
        let Some(remaining) = strict_checks.checked_sub(1) else {
            return Ok(None);
        };
        // Debit before the first receipt read, not after it returns.
        *strict_checks = remaining;
        validate_pool_transaction_metadata_entry_with(entry, root, keyspace, |key, reason| {
            if pool.has_complete_raw_protection_mirror() {
                // Reclaim's reusable evidence covers both target slots.
                pool.get_with_current_receipt(DeviceIoClass::Metadata, key)?
                    .map(|(bytes, _)| bytes)
                    .ok_or(FileSystemError::CorruptState { reason })
            } else {
                read_pool_transaction_object(pool, key, reason)
            }
        })?;
        let dependencies = pool_retained_chunk_dependencies(pool, keyspace, entry)?;
        if let Some(identity) = identity {
            let dedup = dependencies.and_then(|keys| {
                pool.raw_protection_identity(DeviceIoClass::Data, keys[0])
                    .map(|identity| (keys, identity))
            });
            if dependencies.is_none() || dedup.is_some() {
                self.remember(keyspace, entry, identity, dedup);
            }
        }
        Ok(Some(dependencies))
    }
}

mod paged_reclaim;
use paged_reclaim::PagedReclaimManifest;

/// One exact canonical filesystem graph. Dropping this cursor grants no
/// deletion authority. Every entry must be checked before its set is usable.
#[derive(Debug)]
pub(crate) struct CanonicalReclaimWalk {
    root: RootCommitRecord,
    keyspace: FilesystemObjectKeyspace,
    entries: std::vec::IntoIter<TransactionManifestEntry>,
    paged: Option<Box<PagedReclaimManifest>>,
}

pub(crate) enum ReclaimEdge {
    End,
    Deferred,
    PageRead,
    Visited,
}

impl CanonicalReclaimWalk {
    pub(crate) fn begin(
        pool: &Pool,
        keyspace: FilesystemObjectKeyspace,
        root: &CommittedRootSummary,
        authentication_key: RootAuthenticationKey,
        keys: &mut HashSet<ObjectKey>,
    ) -> Result<Self> {
        let root = root_commit_from_summary(root);
        let (_, manifest, pages) = read_pool_authenticated_transaction_manifest(
            pool,
            &root,
            authentication_key,
            keyspace,
        )?;
        keys.extend(pages);
        let walk = Self { root, keyspace, entries: manifest.entries.into_iter(), paged: None };
        walk.protect_envelope(keys);
        Ok(walk)
    }

    pub(crate) fn begin_idle(
        pool: &Pool,
        keyspace: FilesystemObjectKeyspace,
        summary: &CommittedRootSummary,
        key: RootAuthenticationKey,
        keys: &mut HashSet<ObjectKey>,
    ) -> Result<Self> {
        if !pool.has_single_raw_checkpoint_inventory()
            || !manifest_requires_pages(summary.manifest_entry_count)
        {
            return Self::begin(pool, keyspace, summary, key, keys);
        }
        let root = root_commit_from_summary(summary);
        let (authentication, _, marker) =
            read_transaction_envelope_head(&root, key, keyspace, |part, key| {
                read_pool_transaction_envelope_part(pool, part, key)
            })?;
        let Some((len, pages)) = manifest_page_keys(
            keyspace, root.transaction_id, &marker, Some(root.manifest_entry_count),
        )? else {
            return Err(FileSystemError::CorruptState {
                reason: "paged reclaim requires a manifest page marker",
            });
        };
        let paged = Box::new(PagedReclaimManifest::new(len, pages, authentication.manifest_digest));
        let walk = Self { root, keyspace, entries: Vec::new().into_iter(), paged: Some(paged) };
        walk.protect_envelope(keys);
        Ok(walk)
    }

    pub(crate) fn from_inline_envelope(
        summary: &CommittedRootSummary, keyspace: FilesystemObjectKeyspace,
        key: RootAuthenticationKey, [superblock, manifest]: [Vec<u8>; 2],
    ) -> Option<Self> {
        if !manifest.starts_with(&TRANSACTION_MANIFEST_MAGIC) {
            return None;
        }
        let root = root_commit_from_summary(summary);
        let mut superblock = Some(superblock);
        let mut manifest = Some(manifest);
        let (_, manifest, _) = read_authenticated_transaction_envelope(&root, key, keyspace, |part, _| {
            Ok(match part {
                TransactionEnvelopePart::Superblock => superblock.take(),
                TransactionEnvelopePart::Manifest => manifest.take(),
                TransactionEnvelopePart::Page => None,
            })
        }).ok()?;
        Some(Self { root, keyspace, entries: manifest.entries.into_iter(), paged: None })
    }

    pub(crate) fn protect_envelope(&self, keys: &mut HashSet<ObjectKey>) {
        keys.insert(self.keyspace.transaction_superblock(self.root.transaction_id));
        keys.insert(self.keyspace.transaction_manifest(self.root.transaction_id));
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.entries.as_slice().is_empty()
            && self.paged.as_ref().is_none_or(|manifest| manifest.is_complete())
    }

    /// Check one edge. A cache miss consumes the strict-check budget;
    /// every edge consumes the caller's visit budget. Deferral does not
    /// consume the unchecked edge or make a partial walk usable.
    pub(crate) fn advance(
        &mut self,
        pool: &Pool,
        keys: &mut HashSet<ObjectKey>,
        evidence: &mut ReclaimEntryEvidence,
        strict_checks: &mut usize,
    ) -> Result<ReclaimEdge> {
        let paged_entry;
        let entry = if let Some(paged) = self.paged.as_mut() {
            if paged.is_complete() {
                return Ok(ReclaimEdge::End);
            }
            if let Some(entry) = paged.entry()? {
                paged_entry = entry;
                &paged_entry
            } else {
                let Some(remaining) = strict_checks.checked_sub(1) else {
                    return Ok(ReclaimEdge::Deferred);
                };
                *strict_checks = remaining;
                if let Some(page) = paged.read_next(&self.root, |key| {
                    // This cursor is only used on a raw singleton whose Data
                    // and Metadata slots are on the same member. Refuse an
                    // oversized slot before allocating or reading its body.
                    if pool.raw_primary_store().location_of(key).is_some_and(|location| {
                        location.payload_len > crate::root_authentication_wire::MANIFEST_MAX_PAGE as u64
                    }) {
                        return Err(FileSystemError::CorruptState {
                            reason: "filesystem transaction manifest page has wrong length",
                        });
                    }
                    read_pool_transaction_envelope_part(pool, TransactionEnvelopePart::Page, key)
                })? {
                    keys.insert(page);
                }
                return Ok(ReclaimEdge::PageRead);
            }
        } else {
            let Some(entry) = self.entries.as_slice().first() else {
                return Ok(ReclaimEdge::End);
            };
            entry
        };
        let Some(dependencies) =
            evidence.observe(pool, entry, &self.root, self.keyspace, strict_checks)?
        else {
            return Ok(ReclaimEdge::Deferred);
        };
        if let Some(dependencies) = dependencies {
            keys.extend(dependencies);
        }
        keys.insert(entry.object_key);
        if let Some(paged) = self.paged.as_mut() {
            paged.consume(entry.object_key);
        } else {
            self.entries.next();
        }
        Ok(ReclaimEdge::Visited)
    }
}

pub(crate) fn collect_canonical_reclaim_keys(
    pool: &Pool,
    keyspace: FilesystemObjectKeyspace,
    roots: &[CommittedRootSummary],
    authentication_key: RootAuthenticationKey,
    evidence: &mut ReclaimEntryEvidence,
    mut strict_checks: usize,
) -> Result<Option<HashSet<ObjectKey>>> {
    let mut keys = HashSet::new();
    for root in roots {
        let mut walk = CanonicalReclaimWalk::begin(
            pool,
            keyspace,
            root,
            authentication_key,
            &mut keys,
        )?;
        loop {
            match walk.advance(pool, &mut keys, evidence, &mut strict_checks)? {
                ReclaimEdge::End => break,
                ReclaimEdge::Deferred => return Ok(None),
                ReclaimEdge::Visited | ReclaimEdge::PageRead => {}
            }
        }
    }
    Ok(Some(keys))
}

fn plan_root_retention_source<S: CommittedRootRecoverySource>(
    source: &mut S,
    policy: RootRetentionPolicy,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RootRetentionPlan> {
    policy.validate()?;
    let RecoveryAuditDetails {
        report: audit,
        validated_roots,
        quorum_candidates,
    } = audit_recovery_source_details(source, root_authentication_key)?;
    let retention_debt = RootRetentionDebt {
        policy_required_committed_roots: policy.protected_committed_roots,
        valid_committed_roots_available: audit.valid_committed_roots.len(),
        missing_committed_roots: policy
            .protected_committed_roots
            .saturating_sub(audit.valid_committed_roots.len()),
    };
    let mut protected_roots = audit.valid_committed_roots.clone();
    protected_roots.sort_by(|lhs, rhs| rhs.transaction_id.cmp(&lhs.transaction_id));
    protected_roots.truncate(policy.protected_committed_roots);

    let mut protected_candidates = Vec::with_capacity(protected_roots.len());
    for summary in &protected_roots {
        let validated = validated_roots
            .iter()
            .find(|validated| validated.candidate.root.summary() == *summary)
            .cloned()
            .ok_or(FileSystemError::CorruptState {
                reason: "retention planner lost a Pool-mountable committed-root candidate",
            })?;
        protected_candidates.push(validated);
    }
    expand_data_retaining_snapshot_roots(
        source,
        &quorum_candidates,
        &mut protected_candidates,
        root_authentication_key,
    )?;
    protected_roots = protected_candidates
        .iter()
        .map(|validated| validated.candidate.root.summary())
        .collect();

    let mut protected_keys = BTreeSet::new();
    let mut protected_root_slot_locations = Vec::new();
    for validated in &protected_candidates {
        let summary = validated.candidate.root.summary();
        // Exact locations currently identify primary-store segments only.
        // If a mountable root exists solely on non-primary supporters, refuse
        // compaction rather than preserving the wrong primary slot version.
        protected_root_slot_locations.extend(root_slot_locations_for_summary(
            source.raw_store(),
            &summary,
        )?);
        protected_keys.extend(object_keys_for_validated_root_candidate(
            source,
            &validated.candidate,
            root_authentication_key,
            false,
        )?);
    }

    let live_keys = source.raw_store().list_keys();
    let reclaimable_live_object_keys = live_keys
        .iter()
        .copied()
        .filter(|key| !protected_keys.contains(key))
        .collect();

    Ok(RootRetentionPlan {
        design_rule: PRODUCTION_RECOVERY_DOCTRINE,
        planner_is_not_fsck: RETENTION_RECLAMATION_IS_NOT_FSCK,
        policy,
        audit,
        retention_debt,
        protected_committed_roots: protected_roots,
        protected_object_keys: protected_keys.into_iter().collect(),
        protected_root_slot_locations,
        live_object_keys_seen: live_keys.len() as u64,
        reclaimable_live_object_keys,
        mutating_reclamation_allowed: false,
        production_fsck_required: false,
    })
}

fn validated_root_for_summary<S: CommittedRootRecoverySource>(
    source: &mut S,
    quorum_candidates: &[QuorumRootCandidate],
    summary: &CommittedRootSummary,
    root_authentication_key: RootAuthenticationKey,
) -> Result<ValidatedCommittedRoot> {
    let mut matching = quorum_candidates
        .iter()
        .filter(|candidate| candidate.root.summary() == *summary);
    let candidate = matching
        .next()
        .cloned()
        .ok_or(FileSystemError::CorruptState {
            reason: "retained snapshot root lacks committed-root quorum",
        })?;
    if matching.next().is_some() {
        return Err(FileSystemError::CorruptState {
            reason: "retained snapshot root has ambiguous committed-root quorum",
        });
    }
    let state = source.load_committed_state(
        &candidate.root,
        &candidate.supporting_store_indices,
        root_authentication_key,
    )?;
    Ok(ValidatedCommittedRoot { candidate, state })
}

fn expand_data_retaining_snapshot_roots<S: CommittedRootRecoverySource>(
    source: &mut S,
    quorum_candidates: &[QuorumRootCandidate],
    protected_roots: &mut Vec<ValidatedCommittedRoot>,
    root_authentication_key: RootAuthenticationKey,
) -> Result<()> {
    let mut cursor = 0;
    while cursor < protected_roots.len() {
        let parent_transaction_id = protected_roots[cursor].candidate.root.transaction_id;
        let snapshot_roots = snapshot_retained_roots(&protected_roots[cursor].state);
        for summary in snapshot_roots {
            if summary.transaction_id >= parent_transaction_id {
                return Err(FileSystemError::CorruptState {
                    reason:
                        "retention planner found a snapshot root at or after its containing root",
                });
            }
            if protected_roots
                .iter()
                .any(|validated| validated.candidate.root.summary() == summary)
            {
                continue;
            }
            protected_roots.push(validated_root_for_summary(
                source,
                quorum_candidates,
                &summary,
                root_authentication_key,
            )?);
        }
        cursor += 1;
    }
    Ok(())
}

fn read_primary_retention_bytes(
    store: &LocalObjectStore,
    key: ObjectKey,
) -> Result<Option<Vec<u8>>> {
    store
        .location_of(key)
        .map(|location| {
            store
                .read_location_from_store(0, location)
                .map_err(FileSystemError::from)
        })
        .transpose()
}

fn require_primary_retention_bytes(
    store: &LocalObjectStore,
    key: ObjectKey,
    expected_checksum: IntegrityDigest64,
    missing_reason: &'static str,
) -> Result<Vec<u8>> {
    let bytes = read_primary_retention_bytes(store, key)?.ok_or(FileSystemError::CorruptState {
        reason: missing_reason,
    })?;
    if checksum64(&bytes) != expected_checksum {
        return Err(FileSystemError::CorruptState {
            reason: "retention planner: primary protected object checksum changed",
        });
    }
    Ok(bytes)
}

fn object_keys_for_validated_root_candidate<S: CommittedRootRecoverySource>(
    source: &S,
    candidate: &QuorumRootCandidate,
    root_authentication_key: RootAuthenticationKey,
    content_only: bool,
) -> Result<BTreeSet<ObjectKey>> {
    let transaction = read_transaction_candidate_objects(
        source.raw_store(),
        &candidate.root,
        &candidate.supporting_store_indices,
        root_authentication_key,
    )?;
    let mut keys = BTreeSet::new();
    if !content_only {
        keys.insert(root_slot_object_key(candidate.root.slot));
        keys.insert(transaction_superblock_object_key(
            candidate.root.transaction_id,
        ));
        keys.insert(transaction_manifest_object_key(
            candidate.root.transaction_id,
        ));
        require_primary_retention_bytes(
            source.raw_store(),
            transaction_superblock_object_key(candidate.root.transaction_id),
            candidate.root.superblock_checksum,
            "retention planner: primary cannot preserve the protected transaction superblock",
        )?;
        let key = transaction_manifest_object_key(candidate.root.transaction_id);
        let store = source.raw_store();
        let stored =
            read_primary_retention_bytes(store, key)?.ok_or(FileSystemError::CorruptState {
                reason:
                    "retention planner: primary cannot preserve the protected transaction manifest",
            })?;
        let primary_pages = manifest_page_keys(
            FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
            candidate.root.transaction_id,
            &stored,
            Some(candidate.root.manifest_entry_count),
        )?
        .map(|(_, keys)| keys.collect::<Vec<_>>())
        .unwrap_or_default();
        let bytes = read_transaction_manifest_payload(
            FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
            candidate.root.transaction_id,
            stored,
            Some(candidate.root.manifest_entry_count),
            |page| read_primary_retention_bytes(store, page),
        )?;
        let authentication =
            validate_root_authentication_record(&candidate.root, root_authentication_key)?;
        validate_root_transaction_manifest_bytes(&candidate.root, &authentication, &bytes)?;
        keys.extend(primary_pages);
    }

    for entry in &transaction.manifest.entries {
        let is_content = matches!(
            entry.role,
            TransactionManifestObjectRole::VersionedContent
                | TransactionManifestObjectRole::VersionedContentChunk
        );
        if !content_only || is_content {
            keys.insert(entry.object_key);
        }
        if !content_only {
            require_primary_retention_bytes(
                source.raw_store(),
                entry.object_key,
                entry.checksum,
                "retention planner: primary cannot preserve a protected manifest object",
            )?;
        }
        if entry.role != TransactionManifestObjectRole::VersionedContentChunk {
            continue;
        }

        let chunk_bytes = source
            .read_current_content_for_retention(entry.object_key)?
            .ok_or(FileSystemError::CorruptState {
                reason: "retention planner: committed content chunk is missing",
            })?;
        if checksum64(&chunk_bytes) != entry.checksum {
            return Err(FileSystemError::CorruptState {
                reason: "retention planner: committed content chunk checksum changed",
            });
        }
        if !is_dedup_redirect(&chunk_bytes) {
            continue;
        }
        let canonical_key = decode_dedup_redirect(&chunk_bytes)?;
        let canonical_bytes = source
            .read_current_content_for_retention(canonical_key)?
            .ok_or(FileSystemError::CorruptState {
                reason: "retention planner: dedup redirect target is missing",
            })?;
        let canonical_chunk = decode_content_chunk(&canonical_bytes)?;
        let fingerprint = compute_content_fingerprint(&canonical_chunk.bytes);
        if content_dedup_object_key(&fingerprint) != canonical_key {
            return Err(FileSystemError::CorruptState {
                reason: "retention planner: dedup redirect target has the wrong content identity",
            });
        }
        if !content_only {
            let primary_location = source.raw_store().location_of(canonical_key).ok_or(
                FileSystemError::CorruptState {
                    reason: "retention planner: primary cannot preserve a dedup redirect target",
                },
            )?;
            let primary_bytes = source
                .raw_store()
                .read_location_from_store(0, primary_location)?;
            let primary_chunk = decode_content_chunk(&primary_bytes)?;
            let primary_fingerprint = compute_content_fingerprint(&primary_chunk.bytes);
            if content_dedup_object_key(&primary_fingerprint) != canonical_key {
                return Err(FileSystemError::CorruptState {
                    reason:
                        "retention planner: primary dedup target has the wrong content identity",
                });
            }
        }
        keys.insert(canonical_key);
    }
    Ok(keys)
}

pub(crate) fn reclaim_protected_content_keys_pool(
    pool: &mut Pool,
    root_authentication_key: RootAuthenticationKey,
    current_root: &CommittedRootSummary,
    state: &FileSystemState,
) -> Result<BTreeSet<ObjectKey>> {
    let keyspace = FilesystemObjectKeyspace::new(state.dataset_id());
    let RecoveryAuditDetails {
        validated_roots: protected_roots,
        ..
    } = audit_recovery_source_details(pool, root_authentication_key)?;

    // Protect every current root-ring fallback. Snapshot sources are
    // independently reachable through canonical typed snapshot roots and do
    // not need to remain the newest physical version of their old slot.
    let mut protected_keys = BTreeSet::new();
    for validated in protected_roots {
        protected_keys.extend(object_keys_for_validated_root_candidate(
            pool,
            &validated.candidate,
            root_authentication_key,
            true,
        )?);
    }
    protected_keys.extend(pool_object_keys_for_committed_root_summary_in_keyspace(
        pool,
        current_root,
        root_authentication_key,
        keyspace,
    )?);
    for summary in snapshot_retained_roots(state) {
        if &summary != current_root {
            protected_keys.extend(pool_object_keys_for_committed_root_summary_in_keyspace(
                pool,
                &summary,
                root_authentication_key,
                keyspace,
            )?);
        }
    }
    Ok(protected_keys)
}

// Reclaim and its preflight must use the same primary-member manifest read.
pub(crate) fn read_primary_retention_manifest(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
) -> Result<(TransactionManifestRecord, Vec<ObjectKey>)> {
    let authentication = validate_root_authentication_record(root, root_authentication_key)?;
    let manifest_key = keyspace.transaction_manifest(root.transaction_id);
    let stored = read_primary_retention_bytes(store, manifest_key)?.ok_or(
        FileSystemError::CorruptState {
            reason: "retention planner: primary committed root manifest is missing",
        },
    )?;
    let pages = manifest_page_keys(keyspace, root.transaction_id, &stored, Some(root.manifest_entry_count))?
        .map_or_else(Vec::new, |(_, keys)| keys.collect());
    let bytes = read_transaction_manifest_payload(
        keyspace, root.transaction_id, stored, Some(root.manifest_entry_count),
        |key| read_primary_retention_bytes(store, key),
    )?;
    let manifest = validate_root_transaction_manifest_bytes(root, &authentication, &bytes)?;
    Ok((manifest, pages))
}

pub(crate) fn object_keys_for_committed_root_summary_in_keyspace(
    store: &mut LocalObjectStore,
    summary: &CommittedRootSummary,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
) -> Result<BTreeSet<ObjectKey>> {
    let root = root_commit_from_summary(summary);
    let mut keys = BTreeSet::new();
    keys.insert(keyspace.root_slot(root.slot));
    keys.insert(keyspace.transaction_superblock(root.transaction_id));

    if root.has_manifest() {
        keys.insert(keyspace.transaction_manifest(root.transaction_id));
        let (manifest, pages) = read_primary_retention_manifest(store, &root, root_authentication_key, keyspace)?;
        keys.extend(pages);
        for entry in &manifest.entries {
            keys.insert(entry.object_key);
        }
        // Protect canonical content-dedup keys. The transaction manifest
        // lists per-inode chunk keys (VersionedContentChunk) but never the
        // canonical content-dedup targets they redirect to.  Without explicit
        // protection, auto-compaction reclaims the shared canonical data,
        // silently corrupting every inode whose chunk redirects to it.
        for entry in &manifest.entries {
            if entry.role != TransactionManifestObjectRole::VersionedContentChunk {
                continue;
            }
            if let Ok(Some(chunk_bytes)) = store.get(entry.object_key) {
                if is_dedup_redirect(&chunk_bytes) {
                    if let Ok(canonical_key) = decode_dedup_redirect(&chunk_bytes) {
                        let physical_canonical_key = keyspace.scope(canonical_key);
                        keys.insert(physical_canonical_key);
                        if let Ok(Some(canonical_bytes)) = store.get(physical_canonical_key) {
                            if let Ok(canonical_chunk) = decode_content_chunk(&canonical_bytes) {
                                let fingerprint =
                                    compute_content_fingerprint(&canonical_chunk.bytes);
                                if content_dedup_object_key(&fingerprint) == canonical_key {
                                    keys.insert(keyspace.content_dedup_refcount(&fingerprint));
                                }
                            }
                        }
                    }
                }
            }
        }
        return Ok(keys);
    }

    let state = load_state_from_transaction_with_manifest_validation_in_keyspace(
        store,
        &root,
        root_authentication_key,
        true,
        keyspace,
    )?;
    for inode in state.inodes.values() {
        keys.insert(keyspace.transaction_inode(root.transaction_id, inode.inode_id));
        if inode.carries_child_namespace() {
            keys.insert(keyspace.transaction_directory(root.transaction_id, inode.inode_id));
        }
        if inode.is_file_like() {
            let key = keyspace.content(inode.inode_id, inode.data_version);
            if inode.size > 0 || store.contains_key(key) {
                keys.insert(key);
            }
        }
    }
    Ok(keys)
}

pub(crate) fn root_slot_locations_for_summary(
    store: &LocalObjectStore,
    summary: &CommittedRootSummary,
) -> Result<Vec<ObjectLocation>> {
    let slot_key = root_slot_object_key(summary.slot);
    let mut matches = Vec::new();
    for location in store.version_locations_of(slot_key) {
        let bytes = match store.get_at_location(location) {
            Ok(bytes) => bytes,
            Err(err) if is_skippable_store_error(&err) => continue,
            Err(err) => return Err(FileSystemError::from(err)),
        };
        let root = match decode_root_commit(&bytes) {
            Ok(root) => root,
            Err(_) => continue,
        };
        if root.summary() == *summary {
            matches.push(location);
        }
    }
    if matches.is_empty() {
        return Err(FileSystemError::CorruptState {
            reason: "retention planner: protected committed root slot location is missing",
        });
    }
    Ok(matches)
}

pub(crate) fn root_commit_from_summary(summary: &CommittedRootSummary) -> RootCommitRecord {
    RootCommitRecord {
        slot: summary.slot,
        transaction_id: summary.transaction_id,
        generation: summary.generation,
        next_inode_id: summary.next_inode_id,
        inode_count: summary.inode_count,
        superblock_checksum: summary.superblock_checksum,
        manifest_checksum: summary.manifest_checksum,
        manifest_entry_count: summary.manifest_entry_count,
        root_authentication: match (
            summary.root_authentication_policy_epoch,
            summary.root_authentication_algorithm_suite_id,
            summary.superblock_digest,
            summary.manifest_digest,
            summary.intent_coverage,
            summary.root_authentication_code,
        ) {
            (
                Some(policy_epoch),
                Some(algorithm_suite_id),
                Some(superblock_digest),
                Some(manifest_digest),
                Some(intent_coverage),
                Some(authentication_code),
            ) => Some(RootAuthenticationRecord {
                record_version: ROOT_AUTHENTICATION_RECORD_VERSION,
                algorithm_suite_id,
                policy_epoch,
                superblock_digest,
                manifest_digest,
                intent_coverage,
                authentication_code,
            }),
            _ => None,
        },
    }
}

pub(crate) fn allocator_report_for_state_pool(
    pool: &mut Pool,
    state: &FileSystemState,
    policy: LocalStorageAllocatorPolicy,
    root_authentication_key: RootAuthenticationKey,
) -> Result<LocalStorageAllocatorReport> {
    policy.validate()?;
    let current_entries = content_allocation_entries_for_state_pool(pool, state)?;
    let protected_roots = snapshot_retained_roots(state);
    let mut protected_entries = BTreeMap::new();
    for summary in &protected_roots {
        let root = root_commit_from_summary(summary);
        let committed_state = load_state_from_transaction_pool_for_dataset(
            pool,
            state.dataset_id(),
            &root,
            root_authentication_key,
        )?;
        merge_allocation_entries(
            &mut protected_entries,
            content_allocation_entries_for_state_pool(pool, &committed_state)?,
        );
    }
    allocator_report_from_entries(
        state,
        policy,
        protected_roots.len() as u64,
        current_entries,
        protected_entries,
    )
}

fn allocator_report_from_entries(
    state: &FileSystemState,
    policy: LocalStorageAllocatorPolicy,
    protected_committed_roots: u64,
    current_entries: BTreeMap<ObjectKey, u64>,
    protected_entries: BTreeMap<ObjectKey, u64>,
) -> Result<LocalStorageAllocatorReport> {
    let unique_current_content_objects = current_entries.len() as u64;
    let current_namespace_allocated_bytes = allocation_bytes(&current_entries)?;
    let protected_committed_root_allocated_bytes = allocation_bytes(&protected_entries)?;
    let mut reserved_entries = protected_entries.clone();
    merge_allocation_entries(&mut reserved_entries, current_entries);
    let allocator_reserved_bytes = allocation_bytes(&reserved_entries)?;
    let reusable_free_bytes = policy
        .content_capacity_bytes
        .saturating_sub(allocator_reserved_bytes);
    let inode_count = state.inodes.len() as u64;
    Ok(LocalStorageAllocatorReport {
        spec: LOCAL_STORAGE_ALLOCATOR_SPEC,
        policy,
        grain_bytes: content_chunk_size() as u64,
        current_namespace_allocated_bytes,
        protected_committed_root_allocated_bytes,
        protected_committed_roots,
        unique_current_content_objects,
        unique_protected_content_objects: protected_entries.len() as u64,
        allocator_reserved_bytes,
        pending_free_bytes: allocator_reserved_bytes
            .saturating_sub(current_namespace_allocated_bytes),
        reusable_free_bytes,
        inode_count,
        free_inodes: policy.inode_capacity.saturating_sub(inode_count),
        enospc_enforced: true,
        statfs_capacity_reporting: true,
        production_fsck_required: false,
    })
}

pub(crate) fn protected_committed_content_entries_pool(
    pool: &mut Pool,
    root_authentication_key: RootAuthenticationKey,
    state: &FileSystemState,
) -> Result<BTreeMap<ObjectKey, u64>> {
    let protected_roots = snapshot_retained_roots(state);
    let mut entries = BTreeMap::new();
    for summary in &protected_roots {
        let root = root_commit_from_summary(summary);
        let committed_state = load_state_from_transaction_pool_for_dataset(
            pool,
            state.dataset_id(),
            &root,
            root_authentication_key,
        )?;
        merge_allocation_entries(
            &mut entries,
            content_allocation_entries_for_state_pool(pool, &committed_state)?,
        );
    }
    Ok(entries)
}

pub(crate) fn snapshot_retained_roots(state: &FileSystemState) -> Vec<CommittedRootSummary> {
    // Ordinary root-slot fallback roots are protected by retention/GC policy.
    // Logical content-capacity admission only reserves roots that a live
    // snapshot or clone keeps user-addressable.
    let mut roots = Vec::new();
    for snapshot in state.snapshots.values() {
        if crate::snapshot::snapshot_record_retains_data(snapshot)
            && !roots.contains(&snapshot.root)
        {
            roots.push(snapshot.root.clone());
        }
    }
    roots
}

#[cfg(feature = "replication-io")]
pub(crate) fn roots_with_snapshot_roots(
    mut roots: Vec<CommittedRootSummary>,
    state: &FileSystemState,
) -> Vec<CommittedRootSummary> {
    for snapshot_root in snapshot_retained_roots(state) {
        if !roots.contains(&snapshot_root) {
            roots.push(snapshot_root);
        }
    }
    roots
}

#[cfg(test)]
pub(crate) fn select_latest_committed_root(
    store: &mut LocalObjectStore,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RootSelection> {
    select_latest_committed_root_from_source(store, root_authentication_key)
}

fn scan_quorum_root_candidates<S: CommittedRootRecoverySource>(
    source: &S,
) -> Result<QuorumRootCandidateScan> {
    let quorum = (source.raw_store().stores_count() / 2) + 1;
    let mut encoded_candidates: BTreeMap<(u64, Vec<u8>), BTreeSet<usize>> = BTreeMap::new();
    let mut slots_with_records = BTreeSet::new();
    let mut root_candidate_locations_seen = 0_u64;
    let mut skipped_root_candidates = 0_u64;
    let mut checked_transaction_manifests = 0_u64;
    let mut first_candidate_io_error = None;

    // Retain one store vote per exact encoded candidate. Transaction IDs only
    // group independently quorate roots for ordering and conflict detection;
    // divergent roots must never borrow one another's store votes.
    for slot in 0..FILESYSTEM_ROOT_SLOT_COUNT {
        let slot_key = root_slot_object_key(slot);
        let all_store_locations = source.raw_store().version_locations_across_stores(slot_key);
        if all_store_locations
            .iter()
            .any(|locations| !locations.is_empty())
        {
            slots_with_records.insert(slot);
        }

        for (store_index, locations) in all_store_locations.iter().enumerate() {
            root_candidate_locations_seen =
                root_candidate_locations_seen.saturating_add(locations.len() as u64);
            for location in locations.iter().rev().copied() {
                let bytes = match source
                    .raw_store()
                    .read_location_from_store(store_index, location)
                {
                    Ok(bytes) => bytes,
                    Err(error)
                        if is_skippable_store_error(&error)
                            || is_candidate_local_store_io(&error) =>
                    {
                        skipped_root_candidates = skipped_root_candidates.saturating_add(1);
                        if is_candidate_local_store_io(&error) && first_candidate_io_error.is_none()
                        {
                            first_candidate_io_error = Some(FileSystemError::from(error));
                        }
                        continue;
                    }
                    Err(error) => return Err(FileSystemError::from(error)),
                };
                encoded_candidates
                    .entry((slot, bytes))
                    .or_default()
                    .insert(store_index);
            }
        }
    }

    let mut roots_by_transaction = BTreeMap::new();
    for ((slot, bytes), supporting_store_indices) in encoded_candidates {
        let root = match decode_quorum_root_candidate(slot, &bytes) {
            Ok(root) => root,
            Err(error) if is_skippable_recovery_error(&error) => {
                skipped_root_candidates = skipped_root_candidates.saturating_add(1);
                continue;
            }
            Err(error) => return Err(error),
        };
        if root.slot != slot
            || root.slot != root_slot_for_transaction(root.transaction_id)
            || root.transaction_id < ROOT_COMMIT_MIN_TRANSACTION_ID
        {
            skipped_root_candidates = skipped_root_candidates.saturating_add(1);
            continue;
        }
        if supporting_store_indices.len() < quorum {
            skipped_root_candidates = skipped_root_candidates.saturating_add(1);
            continue;
        }
        if root.has_manifest() {
            checked_transaction_manifests = checked_transaction_manifests.saturating_add(1);
        }
        roots_by_transaction
            .entry(root.transaction_id)
            .or_insert_with(Vec::new)
            .push(QuorumRootCandidate {
                root,
                supporting_store_indices,
            });
    }

    Ok(QuorumRootCandidateScan {
        roots_by_transaction,
        root_slots_seen: slots_with_records.len() as u64,
        root_candidate_locations_seen,
        skipped_root_candidates,
        checked_transaction_manifests,
        first_candidate_io_error,
    })
}

fn select_latest_committed_root_from_source<S: CommittedRootRecoverySource>(
    source: &mut S,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RootSelection> {
    select_committed_root_from_source(source, root_authentication_key, CandidateScope::Recoverable)
}

#[derive(Clone, Copy)]
enum CandidateScope {
    Recoverable,
    Newest,
}

fn select_committed_root_from_source<S: CommittedRootRecoverySource>(
    source: &mut S,
    root_authentication_key: RootAuthenticationKey,
    scope: CandidateScope,
) -> Result<RootSelection> {
    let mut report = RecoveryProbeReport::empty_with_replay_tail(
        source.raw_store().replay_report().repaired_tail_bytes,
    );
    let scan = scan_quorum_root_candidates(source)?;
    if let Some(error) = scan.first_candidate_io_error {
        return Err(error);
    }
    report.root_slot_records_seen = scan.root_candidate_locations_seen;
    report.root_slot_candidates_seen = scan.root_candidate_locations_seen;
    report.skipped_root_candidates = scan.skipped_root_candidates;
    for (_transaction_id, roots) in scan.roots_by_transaction.into_iter().rev() {
        let mut selected = None;
        for candidate in roots {
            match source.load_committed_state(
                &candidate.root,
                &candidate.supporting_store_indices,
                root_authentication_key,
            ) {
                Ok(state) => {
                    report.valid_committed_roots_seen =
                        report.valid_committed_roots_seen.saturating_add(1);
                    if selected.is_some() {
                        return Err(FileSystemError::CorruptState {
                            reason:
                                "conflicting authenticated committed roots share a transaction id",
                        });
                    }
                    selected = Some((candidate.root, state));
                }
                Err(err) if matches!(scope, CandidateScope::Recoverable)
                    && is_skippable_recovery_error(&err) => {
                    report.skipped_root_candidates =
                        report.skipped_root_candidates.saturating_add(1);
                }
                Err(err) => return Err(err),
            }
        }
        if let Some((root, state)) = selected {
            report.selected_slot = Some(root.slot);
            report.selected_transaction_id = Some(root.transaction_id);
            report.selected_generation = Some(root.generation);
            report.selected_inode_count = Some(root.inode_count);
            report.outcome = RecoveryProbeOutcome::SelectedCommittedRoot;
            return Ok(RootSelection {
                report,
                state: Some(state),
                #[cfg(test)]
                selected_root: Some(root.summary()),
            });
        }
    }

    if report.root_slot_records_seen > 0 {
        report.outcome = RecoveryProbeOutcome::ExplicitIntegrityOrMediaError;
    }
    Ok(RootSelection {
        report,
        state: None,
        #[cfg(test)]
        selected_root: None,
    })
}

fn decode_quorum_root_candidate(physical_slot: u64, bytes: &[u8]) -> Result<RootCommitRecord> {
    const ENCODED_VERSION_OFFSET: usize = ROOT_COMMIT_MAGIC.len();
    const ENCODED_VERSION_END: usize = ENCODED_VERSION_OFFSET + 2;
    if bytes.get(..ROOT_COMMIT_MAGIC.len()) == Some(ROOT_COMMIT_MAGIC.as_slice()) {
        if let Some(version_bytes) = bytes.get(ENCODED_VERSION_OFFSET..ENCODED_VERSION_END) {
            let version = u16::from_le_bytes([version_bytes[0], version_bytes[1]]);
            if version > FILESYSTEM_FORMAT_VERSION {
                const RESERVED_END: usize = ENCODED_VERSION_END + 2;
                const SLOT_END: usize = RESERVED_END + 8;
                const TRANSACTION_END: usize = SLOT_END + 8;
                let prefix = bytes
                    .get(..TRANSACTION_END)
                    .ok_or(FileSystemError::Decode {
                        object: "local filesystem root commit",
                        reason: "future-format root candidate lacks the stable authority prefix",
                    })?;
                let reserved = u16::from_le_bytes(
                    prefix[ENCODED_VERSION_END..RESERVED_END]
                        .try_into()
                        .unwrap(),
                );
                let embedded_slot =
                    u64::from_le_bytes(prefix[RESERVED_END..SLOT_END].try_into().unwrap());
                let transaction_id =
                    u64::from_le_bytes(prefix[SLOT_END..TRANSACTION_END].try_into().unwrap());
                if reserved != ROOT_COMMIT_RESERVED
                    || embedded_slot >= FILESYSTEM_ROOT_SLOT_COUNT
                    || embedded_slot != physical_slot
                    || embedded_slot != root_slot_for_transaction(transaction_id)
                    || transaction_id < ROOT_COMMIT_MIN_TRANSACTION_ID
                {
                    return Err(FileSystemError::CorruptState {
                        reason: "future-format root candidate lacks admissible stable authority",
                    });
                }
                return Err(FileSystemError::FormatVersionIncompatible {
                    running_version: FILESYSTEM_FORMAT_VERSION,
                    filesystem_min: version,
                    filesystem_max: version,
                });
            }
        }
    }
    decode_root_commit(bytes)
}

pub(crate) fn load_state_from_transaction(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    load_state_from_transaction_with_manifest_validation(store, root, root_authentication_key, true)
}

/// Load transaction metadata from its authenticated manifest, then validate
/// every nonempty committed file-like inode through current Pool authority.
pub(crate) fn load_state_from_transaction_pool(
    pool: &Pool,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    load_state_from_transaction_pool_for_dataset(
        pool,
        tidefs_pool_runtime::ROOT_DATASET_ID,
        root,
        root_authentication_key,
    )
}

pub(crate) fn load_state_from_transaction_pool_for_dataset(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    load_pool_transaction_for_dataset(
        pool, dataset_id, root, root_authentication_key, TransactionMetadataRead::Recovery,
    )
}

pub(crate) fn scrub_pool_transaction_for_dataset(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<()> {
    let metadata = match pool.redundancy_policy() {
        PoolRedundancyPolicy::Erasure { .. } => TransactionMetadataRead::Scrub(Pool::read_current_erasure_stripe),
        PoolRedundancyPolicy::Replicated { copies: 2 } => TransactionMetadataRead::Scrub(Pool::read_current_mirror_copies),
        PoolRedundancyPolicy::Replicated { copies: 3.. } => TransactionMetadataRead::Scrub(Pool::read_current_multi_replica_copies),
        _ => TransactionMetadataRead::Recovery,
    };
    load_pool_transaction_for_dataset(pool, dataset_id, root, root_authentication_key, metadata).map(drop)
}

type ScrubMetadataRead = fn(&Pool, DeviceIoClass, ObjectKey)
    -> tidefs_local_object_store::Result<Option<(Vec<u8>, PlacementReceipt)>>;

#[derive(Clone, Copy)]
enum TransactionMetadataRead {
    Recovery,
    Scrub(ScrubMetadataRead),
}

fn load_pool_transaction_for_dataset(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    metadata: TransactionMetadataRead,
) -> Result<FileSystemState> {
    let keyspace = FilesystemObjectKeyspace::new(dataset_id);
    let candidate = read_pool_transaction_candidate_objects_with_metadata(
        pool, root, root_authentication_key, keyspace, metadata,
    )?;
    let superblock = decode_candidate_superblock(root, &candidate.superblock_bytes)?;
    let materialized = load_state_from_superblock_for_content_inspection(
        MetadataSource::Candidate(&candidate.objects),
        &superblock,
        root.transaction_id,
        &candidate.manifest.entries,
        keyspace,
    )?;
    validate_transaction_manifest_matches_loaded_state_pool(
        pool,
        root,
        &materialized,
        &candidate.manifest,
        &candidate.superblock_bytes,
        &candidate.objects,
        keyspace,
    )?;
    let mut state = materialized.state;
    state.set_inode_authority_dataset_id(*dataset_id.as_bytes());
    Ok(state)
}

/// Load one exact filesystem transaction while admitting only a durable
/// device-lifecycle receipt transition when ordinary authority is stale.
///
/// Current and retained roots use this same boundary so a crash after one
/// root advances cannot make retry reject another authenticated predecessor.
pub(crate) fn load_state_from_transaction_pool_admitting_pending_device_lifecycle(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    match load_state_from_transaction_pool_for_dataset(
        pool,
        dataset_id,
        root,
        root_authentication_key,
    ) {
        Ok(state) => Ok(state),
        Err(error) => {
            let pending_removal = pool.pending_device_removal_path()?.is_some();
            let pending_replacement = pool.has_device_replacement_predecessor_resume();
            if !pending_removal && !pending_replacement {
                return Err(error);
            }
            load_state_from_transaction_pool_for_pending_device_lifecycle(
                pool,
                dataset_id,
                root,
                root_authentication_key,
            )
        }
    }
}

/// Authenticate one committed root immediately before a comparison-selected
/// replicated chunk repair.
///
/// The current Pool receipt and both target outcomes are refreshed here.  The
/// one selected clean target may supply only the exact content chunk named by
/// that receipt; every metadata object, content manifest, dedup target, and
/// unrelated chunk still uses ordinary strict Pool authority.  The current
/// mounted root uses this form so a comparison cannot authorize writeback for
/// an object absent from the authenticated root.
pub(crate) fn load_replicated_repair_prewrite_root_requiring_reference(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    object_key: ObjectKey,
    expected_receipt: &PlacementReceipt,
    source_device_index: u32,
    corrupt_device_index: u32,
) -> Result<(FileSystemState, RootCommitRecord)> {
    load_replicated_repair_prewrite_root_inner(
        pool,
        dataset_id,
        root,
        root_authentication_key,
        object_key,
        expected_receipt,
        source_device_index,
        corrupt_device_index,
        true,
    )
}

fn load_replicated_repair_recovery_root(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    pending: &[PendingReplicatedRepairRecoveryEvidence],
    completed: &[PendingReplicatedRepairReconciliation],
    require_every_reference: bool,
) -> Result<(FileSystemState, RootCommitRecord, BTreeSet<ObjectKey>)> {
    if pending.is_empty() && completed.is_empty() {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair recovery authentication batch is empty",
        });
    }
    let mut pending_by_key = BTreeMap::new();
    let mut previous_order = None;
    for transition in pending {
        let object_key = transition.predecessor_receipt.object_key;
        let order = (
            object_key,
            transition.predecessor_receipt.generation,
            transition.replacement_receipt.generation,
        );
        let selected_payload = transition.clean_source_payload();
        if previous_order.is_some_and(|previous| previous >= order)
            || selected_payload.len() as u64 != transition.predecessor_receipt.payload_len
            || *blake3::hash(selected_payload).as_bytes()
                != transition.predecessor_receipt.payload_digest
            || transition.clean_source == transition.repaired_target
            || transition.replacement_receipt.object_key != object_key
            || transition.replacement_receipt.generation
                <= transition.predecessor_receipt.generation
            || pending_by_key.insert(object_key, transition).is_some()
        {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair authentication batch is invalid or unordered",
            });
        }
        previous_order = Some(order);
    }
    let mut completed_by_key = BTreeMap::new();
    previous_order = None;
    for transition in completed {
        let order = (
            transition.object_key,
            transition.evidence.embedded_predecessor_generation,
            transition.evidence.current_receipt.generation,
        );
        if previous_order.is_some_and(|previous| previous >= order)
            || pending_by_key.contains_key(&transition.object_key)
            || transition.evidence.current_receipt.object_key != transition.object_key
            || transition.evidence.current_receipt.generation
                <= transition.evidence.embedded_predecessor_generation
            || completed_by_key
                .insert(transition.object_key, transition)
                .is_some()
        {
            return Err(FileSystemError::CorruptState {
                reason: "completed replicated repair recovery batch is invalid or unordered",
            });
        }
        let current = pool
            .replicated_repair_reconciliation_evidence(
                DeviceIoClass::Data,
                transition.object_key,
                transition.evidence.embedded_predecessor_generation,
            )?
            .ok_or(FileSystemError::CorruptState {
                reason: "completed replicated repair recovery evidence disappeared",
            })?;
        if current != transition.evidence {
            return Err(FileSystemError::CorruptState {
                reason: "completed replicated repair recovery evidence changed",
            });
        }
        previous_order = Some(order);
    }

    let keyspace = FilesystemObjectKeyspace::new(dataset_id);
    let candidate =
        read_pool_transaction_candidate_objects(pool, root, root_authentication_key, keyspace)?;
    let superblock = decode_candidate_superblock(root, &candidate.superblock_bytes)?;
    let materialized = load_state_from_superblock_for_content_inspection(
        MetadataSource::Candidate(&candidate.objects),
        &superblock,
        root.transaction_id,
        &candidate.manifest.entries,
        keyspace,
    )?;

    let mut authenticated_content_checksums = BTreeMap::new();
    for entry in &candidate.manifest.entries {
        if entry.role != TransactionManifestObjectRole::VersionedContent {
            continue;
        }
        if authenticated_content_checksums
            .insert(entry.object_key, entry.checksum)
            .is_some()
            || pending_by_key.contains_key(&entry.object_key)
            || completed_by_key.contains_key(&entry.object_key)
        {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair predecessor root has invalid content authority",
            });
        }
    }

    let mut admitted_references = BTreeSet::new();
    validate_transaction_manifest_matches_loaded_state_with_content(
        MetadataSource::Candidate(&candidate.objects),
        root,
        &materialized,
        &candidate.manifest,
        &candidate.superblock_bytes,
        |inode| {
            replicated_repair_recovery_transaction_content_entries(
                pool,
                inode,
                keyspace,
                &authenticated_content_checksums,
                &pending_by_key,
                &completed_by_key,
                &mut admitted_references,
            )
        },
        keyspace,
    )?;
    let mut state = materialized.state;
    if require_every_reference
        && !pending_by_key
            .keys()
            .all(|object_key| admitted_references.contains(object_key))
    {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair predecessor root does not reference every unfinished batch object",
        });
    }
    state.set_inode_authority_dataset_id(*dataset_id.as_bytes());
    Ok((state, root.clone(), admitted_references))
}

fn replicated_repair_recovery_transaction_content_entries(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    authenticated_content_checksums: &BTreeMap<ObjectKey, IntegrityDigest64>,
    pending_by_key: &BTreeMap<ObjectKey, &PendingReplicatedRepairRecoveryEvidence>,
    completed_by_key: &BTreeMap<ObjectKey, &PendingReplicatedRepairReconciliation>,
    admitted_references: &mut BTreeSet<ObjectKey>,
) -> Result<Vec<TransactionManifestEntry>> {
    if inode.size == 0 {
        return Ok(Vec::new());
    }
    let authority = MountedContentReadAuthority::for_dataset(pool, keyspace.dataset_id());
    let logical_content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let content_key = keyspace.scope(logical_content_key);
    let expected_checksum = authenticated_content_checksums
        .get(&content_key)
        .copied()
        .ok_or(FileSystemError::CorruptState {
            reason: "pending replicated repair root is missing authenticated content bytes",
        })?;
    let (content_bytes, _receipt) = authority.read_current_object(logical_content_key)?.ok_or(
        FileSystemError::CorruptState {
            reason: "pending replicated repair root is missing strict content authority",
        },
    )?;
    if checksum64(&content_bytes) != expected_checksum {
        return Err(FileSystemError::CorruptState {
            reason: "pending replicated repair content bytes changed from the authenticated root",
        });
    }
    let layout = crate::content::decode_content_layout(&content_bytes)?;
    crate::content::validate_content_layout(inode.inode_id, inode, &layout)?;
    let mut entries = vec![TransactionManifestEntry {
        role: TransactionManifestObjectRole::VersionedContent,
        object_key: content_key,
        checksum: expected_checksum,
    }];
    let ContentLayout::Chunked(manifest) = layout else {
        return Ok(entries);
    };

    for authenticated_ref in &manifest.chunks {
        if authenticated_ref.is_hole() {
            continue;
        }
        let logical_chunk_key = content_chunk_object_key_for_version(
            manifest.inode_id,
            authenticated_ref.data_version,
            authenticated_ref.chunk_index,
        );
        let chunk_key = keyspace.scope(logical_chunk_key);
        if let Some(transition) = pending_by_key.get(&chunk_key) {
            let selected_payload = transition.clean_source_payload();
            if !admitted_references.insert(chunk_key)
                || authenticated_ref.placement_receipt_generation
                    != transition.predecessor_receipt.generation
                || checksum64(selected_payload) != authenticated_ref.checksum
                || !replicated_repair_prewrite_chunk_payload_matches_ref(
                    &authority,
                    manifest.inode_id,
                    authenticated_ref,
                    selected_payload,
                )?
            {
                return Err(FileSystemError::CorruptState {
                    reason: "pending replicated repair source does not match a unique authenticated batch reference",
                });
            }
        } else if let Some(transition) = completed_by_key.get(&chunk_key) {
            if authenticated_ref.placement_receipt_generation
                == transition.evidence.embedded_predecessor_generation
            {
                if !admitted_references.insert(chunk_key) {
                    return Err(FileSystemError::CorruptState {
                        reason: "completed replicated repair does not match a unique authenticated batch reference",
                    });
                }
                let (_bytes, observed_receipt) = authority
                    .read_current_object(logical_chunk_key)?
                    .ok_or(FileSystemError::ReceiptAuthorityUnavailable {
                        object_key: chunk_key,
                        expected_generation: transition.evidence.current_receipt.generation,
                    })?;
                if observed_receipt != transition.evidence.current_receipt {
                    return Err(FileSystemError::CorruptState {
                        reason:
                            "completed replicated repair receipt changed during batch authentication",
                    });
                }
                let mut current_ref = authenticated_ref.clone();
                current_ref.placement_receipt_generation =
                    transition.evidence.current_receipt.generation;
                let _ = authority.read_chunk(manifest.inode_id, &current_ref)?;
            } else {
                // A completed transition is an authentication exception only
                // while this root still embeds its exact predecessor.  A root
                // that already names the current receipt has no reconciliation
                // obligation, and every other generation must fail through
                // ordinary strict-current receipt authentication.
                let _ = authority.read_chunk(manifest.inode_id, authenticated_ref)?;
            }
        } else {
            let _ = authority.read_chunk(manifest.inode_id, authenticated_ref)?;
        }
        entries.push(TransactionManifestEntry {
            role: TransactionManifestObjectRole::VersionedContentChunk,
            object_key: chunk_key,
            checksum: authenticated_ref.checksum,
        });
    }
    Ok(entries)
}

/// Authenticate every data-retaining snapshot/clone root owned by the
/// predecessor filesystem before completing a pending Pool repair. This is
/// the reopen equivalent of the live repair's retained-root preflight: Pool
/// receipt authority must not advance and only then discover that an admitted
/// fallback root was already invalid.
fn authenticate_pending_replicated_repair_retained_roots(
    runtime: &PoolRuntime,
    source_dataset_id: DatasetId,
    predecessor_state: &FileSystemState,
    root_authentication_key: RootAuthenticationKey,
    pending: &[PendingReplicatedRepairRecoveryEvidence],
    completed: &[PendingReplicatedRepairReconciliation],
) -> Result<()> {
    let Some((source_dataset_path, _parent, dataset_type, _txg, _flags, lifecycle_state)) =
        runtime.dataset_catalog().get_by_id(&source_dataset_id)
    else {
        return Err(FileSystemError::CorruptState {
            reason: "pending replicated repair source dataset is absent from the catalog",
        });
    };
    if dataset_type != DatasetType::Filesystem || lifecycle_state.to_u8() != 0 {
        return Err(FileSystemError::CorruptState {
            reason: "pending replicated repair source dataset is not an active filesystem",
        });
    }

    let mut expected_catalog_names = BTreeSet::new();
    for record in predecessor_state
        .snapshots
        .values()
        .filter(|record| crate::snapshot::snapshot_record_retains_data(record))
    {
        if !crate::snapshot::snapshot_catalog_entry_matches(
            runtime.dataset_catalog(),
            record,
            &source_dataset_path,
            source_dataset_id,
        ) {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair snapshot catalog authority is inconsistent",
            });
        }
        let snapshot_dataset_id =
            crate::snapshot::snapshot_record_dataset_id_for_dataset(record, source_dataset_id);
        let stored_root = runtime.load_snapshot_root(snapshot_dataset_id)?;
        let expected_root =
            crate::snapshot::snapshot_record_typed_root_for_dataset(record, source_dataset_id)?;
        if stored_root != expected_root {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair snapshot typed root is inconsistent",
            });
        }
        let stored_source = runtime.load_root_reference(stored_root.source_reference)?;
        if PoolRuntime::dataset_root_reference(
            stored_root.source_reference.dataset_id,
            stored_root.source_reference.kind,
            stored_root.source_reference.semantic_generation,
            &stored_source,
        ) != stored_root.source_reference
        {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair snapshot source reference is inconsistent",
            });
        }
        let captured_root = root_commit_from_summary(&record.root);
        if stored_source != encode_root_commit(&captured_root) {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair snapshot source bytes changed",
            });
        }
        let (captured_state, authenticated_root, _) = load_replicated_repair_recovery_root(
            runtime.pool(),
            source_dataset_id,
            &captured_root,
            root_authentication_key,
            pending,
            completed,
            false,
        )?;
        if authenticated_root != captured_root
            || captured_state.generation != captured_root.generation
            || authenticated_root.next_inode_id != captured_root.next_inode_id
            || authenticated_root.inode_count != captured_root.inode_count
        {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair retained root failed exact authentication",
            });
        }
        expected_catalog_names.insert(crate::snapshot::snapshot_record_catalog_name_for_dataset(
            record,
            &source_dataset_path,
        ));
    }

    for (entry_name, _dataset_id, entry_type, _txg, _flags, _state) in
        runtime.dataset_catalog().list_all()
    {
        if entry_type == DatasetType::Snapshot
            && runtime
                .dataset_catalog()
                .lineage_parent(&entry_name)
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "pending replicated repair snapshot lineage is invalid",
                })?
                == Some(source_dataset_id)
            && !expected_catalog_names.contains(&entry_name)
        {
            return Err(FileSystemError::CorruptState {
                reason: "pending replicated repair catalog has an unauthenticated retained root",
            });
        }
    }
    Ok(())
}

/// Authenticate a retained root before a comparison-selected replicated
/// chunk repair.  A retained snapshot may legitimately omit the current-file
/// chunk, but if it references the selected key it receives the same exact
/// clean-source validation as the mounted root.
pub(crate) fn load_replicated_repair_prewrite_root(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    object_key: ObjectKey,
    expected_receipt: &PlacementReceipt,
    source_device_index: u32,
    corrupt_device_index: u32,
) -> Result<(FileSystemState, RootCommitRecord)> {
    load_replicated_repair_prewrite_root_inner(
        pool,
        dataset_id,
        root,
        root_authentication_key,
        object_key,
        expected_receipt,
        source_device_index,
        corrupt_device_index,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn load_replicated_repair_prewrite_root_inner(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    object_key: ObjectKey,
    expected_receipt: &PlacementReceipt,
    source_device_index: u32,
    corrupt_device_index: u32,
    require_repaired_reference: bool,
) -> Result<(FileSystemState, RootCommitRecord)> {
    let selected_payload = replicated_repair_prewrite_clean_payload(
        pool,
        object_key,
        expected_receipt,
        source_device_index,
        corrupt_device_index,
    )?;
    let keyspace = FilesystemObjectKeyspace::new(dataset_id);
    let candidate =
        read_pool_transaction_candidate_objects(pool, root, root_authentication_key, keyspace)?;
    let superblock = decode_candidate_superblock(root, &candidate.superblock_bytes)?;
    let materialized = load_state_from_superblock_for_content_inspection(
        MetadataSource::Candidate(&candidate.objects),
        &superblock,
        root.transaction_id,
        &candidate.manifest.entries,
        keyspace,
    )?;

    let mut authenticated_content_checksums = BTreeMap::new();
    for entry in &candidate.manifest.entries {
        if entry.role != TransactionManifestObjectRole::VersionedContent {
            continue;
        }
        if authenticated_content_checksums
            .insert(entry.object_key, entry.checksum)
            .is_some()
        {
            return Err(FileSystemError::CorruptState {
                reason: "replicated repair prewrite root repeats a versioned-content key",
            });
        }
        if entry.object_key == object_key {
            return Err(FileSystemError::CorruptState {
                reason: "replicated repair prewrite refuses inline-content or manifest repair",
            });
        }
    }

    let mut admitted_reference = false;
    validate_transaction_manifest_matches_loaded_state_with_content(
        MetadataSource::Candidate(&candidate.objects),
        root,
        &materialized,
        &candidate.manifest,
        &candidate.superblock_bytes,
        |inode| {
            replicated_repair_prewrite_transaction_content_entries(
                pool,
                inode,
                keyspace,
                &authenticated_content_checksums,
                object_key,
                expected_receipt,
                &selected_payload,
                &mut admitted_reference,
            )
        },
        keyspace,
    )?;
    let mut state = materialized.state;
    if require_repaired_reference && !admitted_reference {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair prewrite root does not contain the selected content chunk",
        });
    }
    state.set_inode_authority_dataset_id(*dataset_id.as_bytes());
    Ok((state, root.clone()))
}

fn replicated_repair_prewrite_clean_payload(
    pool: &Pool,
    object_key: ObjectKey,
    expected_receipt: &PlacementReceipt,
    source_device_index: u32,
    corrupt_device_index: u32,
) -> Result<Vec<u8>> {
    if source_device_index == corrupt_device_index
        || expected_receipt.object_key != object_key
        || expected_receipt.generation == 0
    {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair prewrite selection does not match receipt authority",
        });
    }
    let evidence = pool
        .replicated_receipt_evidence(DeviceIoClass::Data, object_key)?
        .ok_or(FileSystemError::CorruptState {
            reason: "replicated repair prewrite has no current receipt evidence",
        })?;
    if evidence.receipt != *expected_receipt || evidence.targets.len() != 2 {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair prewrite receipt evidence changed after comparison",
        });
    }

    let mut clean_payload = None;
    let mut corrupt_target_seen = false;
    for target in evidence.targets {
        if target.target.device_index == source_device_index {
            if clean_payload.is_some()
                || !matches!(target.outcome, ReplicatedTargetReadOutcome::Clean)
            {
                return Err(FileSystemError::CorruptState {
                    reason: "replicated repair prewrite selected source is not uniquely clean",
                });
            }
            clean_payload = target.payload().map(ToOwned::to_owned);
        } else if target.target.device_index == corrupt_device_index {
            if corrupt_target_seen
                || !matches!(
                    target.outcome,
                    ReplicatedTargetReadOutcome::Corrupt { .. }
                        | ReplicatedTargetReadOutcome::Unreadable
                )
            {
                return Err(FileSystemError::CorruptState {
                    reason: "replicated repair prewrite selected target is not uniquely corrupt",
                });
            }
            corrupt_target_seen = true;
        } else {
            return Err(FileSystemError::CorruptState {
                reason: "replicated repair prewrite evidence contains an unselected target",
            });
        }
    }
    if !corrupt_target_seen {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair prewrite selected corrupt target is absent",
        });
    }
    clean_payload.ok_or(FileSystemError::CorruptState {
        reason: "replicated repair prewrite selected clean payload is absent",
    })
}

#[allow(clippy::too_many_arguments)]
fn replicated_repair_prewrite_transaction_content_entries(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    authenticated_content_checksums: &BTreeMap<ObjectKey, IntegrityDigest64>,
    selected_object_key: ObjectKey,
    expected_receipt: &PlacementReceipt,
    selected_payload: &[u8],
    admitted_reference: &mut bool,
) -> Result<Vec<TransactionManifestEntry>> {
    if inode.size == 0 {
        return Ok(Vec::new());
    }
    let authority = MountedContentReadAuthority::for_dataset(pool, keyspace.dataset_id());
    let logical_content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let content_key = keyspace.scope(logical_content_key);
    let expected_checksum = authenticated_content_checksums
        .get(&content_key)
        .copied()
        .ok_or(FileSystemError::CorruptState {
            reason: "replicated repair prewrite root is missing authenticated content bytes",
        })?;
    let (content_bytes, _receipt) = authority.read_current_object(logical_content_key)?.ok_or(
        FileSystemError::CorruptState {
            reason: "replicated repair prewrite root is missing strict content authority",
        },
    )?;
    if checksum64(&content_bytes) != expected_checksum {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair prewrite content bytes changed from the authenticated root",
        });
    }
    let layout = crate::content::decode_content_layout(&content_bytes)?;
    crate::content::validate_content_layout(inode.inode_id, inode, &layout)?;
    let mut entries = vec![TransactionManifestEntry {
        role: TransactionManifestObjectRole::VersionedContent,
        object_key: content_key,
        checksum: expected_checksum,
    }];
    let ContentLayout::Chunked(manifest) = layout else {
        return Ok(entries);
    };

    for authenticated_ref in &manifest.chunks {
        if authenticated_ref.is_hole() {
            continue;
        }
        let logical_chunk_key = content_chunk_object_key_for_version(
            manifest.inode_id,
            authenticated_ref.data_version,
            authenticated_ref.chunk_index,
        );
        let chunk_key = keyspace.scope(logical_chunk_key);
        if chunk_key == selected_object_key {
            if *admitted_reference
                || authenticated_ref.placement_receipt_generation != expected_receipt.generation
                || checksum64(selected_payload) != authenticated_ref.checksum
                || !replicated_repair_prewrite_chunk_payload_matches_ref(
                    &authority,
                    manifest.inode_id,
                    authenticated_ref,
                    selected_payload,
                )?
            {
                return Err(FileSystemError::CorruptState {
                    reason: "replicated repair prewrite clean payload does not match the authenticated chunk reference",
                });
            }
            *admitted_reference = true;
        } else {
            let _ = authority.read_chunk(manifest.inode_id, authenticated_ref)?;
        }
        entries.push(TransactionManifestEntry {
            role: TransactionManifestObjectRole::VersionedContentChunk,
            object_key: chunk_key,
            checksum: authenticated_ref.checksum,
        });
    }
    Ok(entries)
}

fn replicated_repair_prewrite_chunk_payload_matches_ref(
    authority: &MountedContentReadAuthority<'_>,
    inode_id: InodeId,
    chunk_ref: &ContentChunkRef,
    payload: &[u8],
) -> Result<bool> {
    let decoded_bytes;
    let (chunk_bytes, dedup) = if is_dedup_redirect(payload) {
        let canonical_key = decode_dedup_redirect(payload)?;
        let Some((canonical, _receipt)) = authority.read_current_object(canonical_key)? else {
            return Ok(false);
        };
        decoded_bytes = canonical;
        if content_dedup_object_key(&compute_content_fingerprint(
            &decode_content_chunk(&decoded_bytes)?.bytes,
        )) != canonical_key
        {
            return Ok(false);
        }
        (decoded_bytes.as_slice(), true)
    } else {
        (payload, false)
    };
    let chunk = decode_content_chunk(chunk_bytes)?;
    Ok(chunk.bytes.len() == chunk_ref.len as usize
        && (dedup
            || (chunk.inode_id == inode_id
                && chunk.data_version == chunk_ref.data_version
                && chunk.chunk_index == chunk_ref.chunk_index)))
}

#[cfg(test)]
mod replicated_repair_prewrite_tests {
    use super::*;
    use crate::{LocalFileSystemOpenConfig, LocalStorageAllocatorPolicy, PoolDatasetOwner};
    use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};

    struct CorruptedChunk {
        object_key: ObjectKey,
        receipt: PlacementReceipt,
        source_device_index: u32,
        corrupt_device_index: u32,
    }

    fn replicated_owner() -> (tempfile::TempDir, PoolDatasetOwner) {
        let root = tempfile::tempdir().expect("create replicated repair prewrite tempdir");
        let metadata = root.path().join("metadata");
        std::fs::create_dir_all(&metadata).expect("create metadata directory");
        let mut devices = Vec::new();
        for index in 0..2 {
            let path = root.path().join(format!("device-{index}.img"));
            let file = std::fs::File::create(&path).expect("create block-device image");
            file.set_len(8 * 1024 * 1024)
                .expect("size block-device image");
            devices.push(path);
        }
        let owner = PoolDatasetOwner::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            &metadata,
            "tank",
            PoolRedundancyPolicy::Replicated { copies: 2 },
            "root",
            LocalFileSystemOpenConfig {
                options: StoreOptions::default(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: Some(&devices),
            },
        )
        .expect("open replicated PoolDatasetOwner");
        (root, owner)
    }

    fn current_root(owner: &PoolDatasetOwner) -> RootCommitRecord {
        let dataset_id = DatasetId::from_bytes(owner.mounted_dataset_id());
        let bytes = owner
            .store
            .load_dataset_root(dataset_id, DatasetRootKind::Filesystem)
            .expect("load current filesystem root");
        decode_root_commit(&bytes).expect("decode current filesystem root")
    }

    fn write_chunked_file(owner: &mut PoolDatasetOwner, path: &str, marker: u8) {
        owner
            .create_file(path, 0o644)
            .expect("create chunk fixture");
        owner
            .write_file(path, 0, &vec![marker; 4096])
            .expect("write chunk fixture");
        owner.sync_all().expect("commit chunk fixture");
    }

    fn corrupt_primary_chunk(owner: &mut PoolDatasetOwner, path: &str) -> CorruptedChunk {
        let inode_id = owner.lookup(path).expect("lookup chunk fixture");
        let record = owner
            .filesystem
            .state
            .inodes
            .get(&inode_id)
            .expect("current chunk inode")
            .clone();
        let keyspace =
            FilesystemObjectKeyspace::new(DatasetId::from_bytes(owner.mounted_dataset_id()));
        let content_key = keyspace.content(inode_id, record.data_version);
        let (manifest_bytes, _) = owner
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, content_key)
            .expect("read content manifest")
            .expect("content manifest exists");
        let manifest = decode_content_manifest(&manifest_bytes).expect("decode content manifest");
        let chunk = manifest
            .chunks
            .iter()
            .find(|chunk| !chunk.is_hole())
            .expect("non-hole content chunk");
        let object_key = keyspace.content_chunk(inode_id, chunk.data_version, chunk.chunk_index);
        let (mut encoded, receipt) = owner
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, object_key)
            .expect("read current content chunk")
            .expect("content chunk exists");
        let last = encoded.last_mut().expect("encoded chunk is nonempty");
        *last ^= 0x5a;
        owner
            .store
            .pool_mut()
            .raw_primary_store_mut()
            .put(object_key, &encoded)
            .expect("corrupt one physical chunk target");
        owner
            .store
            .pool_mut()
            .sync_all()
            .expect("sync one-target corruption");

        let evidence = owner
            .store
            .pool()
            .replicated_receipt_evidence(DeviceIoClass::Data, object_key)
            .expect("read corrupt chunk receipt evidence")
            .expect("corrupt chunk has current receipt");
        assert_eq!(evidence.receipt, receipt);
        let source_device_index = evidence
            .targets
            .iter()
            .find(|target| matches!(target.outcome, ReplicatedTargetReadOutcome::Clean))
            .expect("one receipt target remains clean")
            .target
            .device_index;
        let corrupt_device_index = evidence
            .targets
            .iter()
            .find(|target| matches!(target.outcome, ReplicatedTargetReadOutcome::Corrupt { .. }))
            .expect("one receipt target is corrupt")
            .target
            .device_index;
        CorruptedChunk {
            object_key,
            receipt,
            source_device_index,
            corrupt_device_index,
        }
    }

    #[test]
    fn replicated_repair_prewrite_authenticates_only_selected_chunk_source() {
        let (_root, mut owner) = replicated_owner();
        let root_without_selected_chunk = current_root(&owner);
        write_chunked_file(&mut owner, "/selected", 0x41);
        let selected_root = current_root(&owner);
        let selected = corrupt_primary_chunk(&mut owner, "/selected");
        let dataset_id = DatasetId::from_bytes(owner.mounted_dataset_id());

        assert!(load_state_from_transaction_pool_for_dataset(
            owner.store.pool(),
            dataset_id,
            &selected_root,
            RootAuthenticationKey::demo_key(),
        )
        .is_err());
        let (state, authenticated_root) = load_replicated_repair_prewrite_root_requiring_reference(
            owner.store.pool(),
            dataset_id,
            &selected_root,
            RootAuthenticationKey::demo_key(),
            selected.object_key,
            &selected.receipt,
            selected.source_device_index,
            selected.corrupt_device_index,
        )
        .expect("authenticate selected clean chunk source");
        assert_eq!(state.generation, owner.filesystem.state.generation);
        assert_eq!(authenticated_root, selected_root);

        load_replicated_repair_prewrite_root(
            owner.store.pool(),
            dataset_id,
            &root_without_selected_chunk,
            RootAuthenticationKey::demo_key(),
            selected.object_key,
            &selected.receipt,
            selected.source_device_index,
            selected.corrupt_device_index,
        )
        .expect("retained root may omit the selected current chunk");
        assert!(load_replicated_repair_prewrite_root_requiring_reference(
            owner.store.pool(),
            dataset_id,
            &root_without_selected_chunk,
            RootAuthenticationKey::demo_key(),
            selected.object_key,
            &selected.receipt,
            selected.source_device_index,
            selected.corrupt_device_index,
        )
        .is_err());
        assert!(load_replicated_repair_prewrite_root_requiring_reference(
            owner.store.pool(),
            dataset_id,
            &selected_root,
            RootAuthenticationKey::demo_key(),
            selected.object_key,
            &selected.receipt,
            selected.corrupt_device_index,
            selected.source_device_index,
        )
        .is_err());
    }

    #[test]
    fn replicated_repair_prewrite_keeps_unselected_chunks_strict() {
        let (_root, mut owner) = replicated_owner();
        write_chunked_file(&mut owner, "/selected", 0x51);
        write_chunked_file(&mut owner, "/unselected", 0x52);
        let selected_root = current_root(&owner);
        let selected = corrupt_primary_chunk(&mut owner, "/selected");
        let _unselected = corrupt_primary_chunk(&mut owner, "/unselected");
        let dataset_id = DatasetId::from_bytes(owner.mounted_dataset_id());

        assert!(load_replicated_repair_prewrite_root_requiring_reference(
            owner.store.pool(),
            dataset_id,
            &selected_root,
            RootAuthenticationKey::demo_key(),
            selected.object_key,
            &selected.receipt,
            selected.source_device_index,
            selected.corrupt_device_index,
        )
        .is_err());
    }
}

/// Load one authenticated predecessor root after a replicated target repair
/// has advanced exactly one content chunk's Pool receipt.
///
/// This is a reconciliation-only boundary. It reauthenticates the unchanged
/// root, superblock, transaction manifest, metadata, and content-manifest
/// bytes, then admits the newer receipt only for the exact chunk reference and
/// embedded generation named by durable target-only repair evidence. Ordinary
/// recovery and every other content reference remain strict.
pub(crate) fn load_state_from_transaction_pool_for_replicated_repair_reconciliation(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    object_key: ObjectKey,
    embedded_generation: u64,
) -> Result<FileSystemState> {
    load_state_from_transaction_pool_for_replicated_repair_reconciliation_inner(
        pool,
        dataset_id,
        root,
        root_authentication_key,
        object_key,
        embedded_generation,
        false,
    )
}

/// Load an authenticated predecessor root and require it to contain the exact
/// evidence-bound repaired reference.
///
/// The mounted current root must satisfy this stronger form. Retained snapshot
/// roots use the permissive wrapper above because a valid retained snapshot may
/// not reference the repaired current-file chunk at all.
pub(crate) fn load_state_from_transaction_pool_for_replicated_repair_reconciliation_requiring_reference(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    object_key: ObjectKey,
    embedded_generation: u64,
) -> Result<FileSystemState> {
    load_state_from_transaction_pool_for_replicated_repair_reconciliation_inner(
        pool,
        dataset_id,
        root,
        root_authentication_key,
        object_key,
        embedded_generation,
        true,
    )
}

fn load_state_from_transaction_pool_for_replicated_repair_reconciliation_inner(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    object_key: ObjectKey,
    embedded_generation: u64,
    require_repaired_reference: bool,
) -> Result<FileSystemState> {
    let evidence = pool
        .replicated_repair_reconciliation_evidence(
            DeviceIoClass::Data,
            object_key,
            embedded_generation,
        )?
        .ok_or(FileSystemError::CorruptState {
            reason: "replicated repair reconciliation lacks exact durable target-only evidence",
        })?;
    if evidence.embedded_predecessor_generation != embedded_generation
        || evidence.current_receipt.object_key != object_key
        || evidence.current_receipt.generation <= embedded_generation
    {
        return Err(FileSystemError::CorruptState {
            reason:
                "replicated repair reconciliation evidence does not match the requested transition",
        });
    }

    let transition = PendingReplicatedRepairReconciliation {
        object_key,
        evidence,
    };
    load_state_from_transaction_pool_for_replicated_repair_reconciliations_inner(
        pool,
        dataset_id,
        root,
        root_authentication_key,
        std::slice::from_ref(&transition),
        require_repaired_reference,
    )
}

/// Authenticate a predecessor root while admitting an exact deterministic set
/// of completed target-only repair receipt transitions.
pub(crate) fn load_state_from_transaction_pool_for_replicated_repair_reconciliations(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    transitions: &[PendingReplicatedRepairReconciliation],
) -> Result<FileSystemState> {
    load_state_from_transaction_pool_for_replicated_repair_reconciliations_inner(
        pool,
        dataset_id,
        root,
        root_authentication_key,
        transitions,
        false,
    )
}

/// Current-root form of the batch reconciliation loader. Every supplied
/// transition must be referenced exactly once; missing or extra stale receipt
/// authority fails closed.
pub(crate) fn load_state_from_transaction_pool_for_replicated_repair_reconciliations_requiring_references(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    transitions: &[PendingReplicatedRepairReconciliation],
) -> Result<FileSystemState> {
    load_state_from_transaction_pool_for_replicated_repair_reconciliations_inner(
        pool,
        dataset_id,
        root,
        root_authentication_key,
        transitions,
        true,
    )
}

fn load_state_from_transaction_pool_for_replicated_repair_reconciliations_inner(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    transitions: &[PendingReplicatedRepairReconciliation],
    require_every_reference: bool,
) -> Result<FileSystemState> {
    if transitions.is_empty() {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair reconciliation batch is empty",
        });
    }
    let mut transitions_by_key = BTreeMap::new();
    let mut previous_order = None;
    for transition in transitions {
        let order = (
            transition.object_key,
            transition.evidence.embedded_predecessor_generation,
            transition.evidence.current_receipt.generation,
        );
        if previous_order.is_some_and(|previous| previous >= order)
            || transition.evidence.current_receipt.object_key != transition.object_key
            || transition.evidence.current_receipt.generation
                <= transition.evidence.embedded_predecessor_generation
            || transitions_by_key
                .insert(transition.object_key, transition)
                .is_some()
        {
            return Err(FileSystemError::CorruptState {
                reason: "replicated repair reconciliation batch is not uniquely ordered",
            });
        }
        let current = pool
            .replicated_repair_reconciliation_evidence(
                DeviceIoClass::Data,
                transition.object_key,
                transition.evidence.embedded_predecessor_generation,
            )?
            .ok_or(FileSystemError::CorruptState {
                reason: "replicated repair reconciliation batch evidence disappeared",
            })?;
        if current != transition.evidence {
            return Err(FileSystemError::CorruptState {
                reason: "replicated repair reconciliation batch evidence changed",
            });
        }
        previous_order = Some(order);
    }

    let keyspace = FilesystemObjectKeyspace::new(dataset_id);
    let candidate =
        read_pool_transaction_candidate_objects(pool, root, root_authentication_key, keyspace)?;
    let superblock = decode_candidate_superblock(root, &candidate.superblock_bytes)?;
    let materialized = load_state_from_superblock_for_content_inspection(
        MetadataSource::Candidate(&candidate.objects),
        &superblock,
        root.transaction_id,
        &candidate.manifest.entries,
        keyspace,
    )?;

    let mut authenticated_content_checksums = BTreeMap::new();
    for entry in &candidate.manifest.entries {
        if entry.role != TransactionManifestObjectRole::VersionedContent {
            continue;
        }
        if authenticated_content_checksums
            .insert(entry.object_key, entry.checksum)
            .is_some()
        {
            return Err(FileSystemError::CorruptState {
                reason: "replicated repair predecessor manifest repeats a versioned-content key",
            });
        }
    }

    let mut admitted_transitions = BTreeSet::new();
    validate_transaction_manifest_matches_loaded_state_with_content(
        MetadataSource::Candidate(&candidate.objects),
        root,
        &materialized,
        &candidate.manifest,
        &candidate.superblock_bytes,
        |inode| {
            replicated_repair_reconciliations_transaction_content_entries(
                pool,
                inode,
                keyspace,
                &authenticated_content_checksums,
                &transitions_by_key,
                &mut admitted_transitions,
            )
        },
        keyspace,
    )?;
    let mut state = materialized.state;
    if require_every_reference && admitted_transitions.len() != transitions.len() {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair predecessor root does not contain every evidence-bound content chunk",
        });
    }
    state.set_inode_authority_dataset_id(*dataset_id.as_bytes());
    Ok(state)
}

fn replicated_repair_reconciliations_transaction_content_entries(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    authenticated_content_checksums: &BTreeMap<ObjectKey, IntegrityDigest64>,
    transitions_by_key: &BTreeMap<ObjectKey, &PendingReplicatedRepairReconciliation>,
    admitted_transitions: &mut BTreeSet<ObjectKey>,
) -> Result<Vec<TransactionManifestEntry>> {
    if inode.size == 0 {
        return Ok(Vec::new());
    }

    let authority = MountedContentReadAuthority::for_dataset(pool, keyspace.dataset_id());
    let logical_content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let content_key = keyspace.scope(logical_content_key);
    let expected_checksum = authenticated_content_checksums
        .get(&content_key)
        .copied()
        .ok_or(FileSystemError::CorruptState {
            reason: "replicated repair predecessor root is missing its authenticated content-manifest checksum",
        })?;
    let (content_bytes, _content_receipt) = authority
        .read_current_object(logical_content_key)?
        .ok_or(FileSystemError::CorruptState {
            reason: "replicated repair predecessor root is missing authenticated content-manifest bytes",
        })?;
    if checksum64(&content_bytes) != expected_checksum {
        return Err(FileSystemError::CorruptState {
            reason: "replicated repair changed authenticated predecessor content-manifest bytes",
        });
    }
    let layout = crate::content::decode_content_layout(&content_bytes)?;
    crate::content::validate_content_layout(inode.inode_id, inode, &layout)?;

    let mut entries = vec![TransactionManifestEntry {
        role: TransactionManifestObjectRole::VersionedContent,
        object_key: content_key,
        checksum: expected_checksum,
    }];
    let ContentLayout::Chunked(manifest) = layout else {
        return Ok(entries);
    };

    for authenticated_ref in &manifest.chunks {
        if authenticated_ref.is_hole() {
            continue;
        }
        let logical_chunk_key = content_chunk_object_key_for_version(
            manifest.inode_id,
            authenticated_ref.data_version,
            authenticated_ref.chunk_index,
        );
        let chunk_key = keyspace.scope(logical_chunk_key);
        if let Some(transition) = transitions_by_key.get(&chunk_key) {
            if authenticated_ref.placement_receipt_generation
                != transition.evidence.embedded_predecessor_generation
                || !admitted_transitions.insert(chunk_key)
            {
                return Err(FileSystemError::CorruptState {
                    reason: "replicated repair predecessor root repeats or changes a batch-bound content chunk",
                });
            }
            let (_bytes, observed_receipt) = authority
                .read_current_object(logical_chunk_key)?
                .ok_or(FileSystemError::ReceiptAuthorityUnavailable {
                    object_key: chunk_key,
                    expected_generation: transition.evidence.current_receipt.generation,
                })?;
            if observed_receipt != transition.evidence.current_receipt {
                return Err(FileSystemError::CorruptState {
                    reason: "replicated repair receipt changed after batch reconciliation evidence was established",
                });
            }
            let mut current_ref = authenticated_ref.clone();
            current_ref.placement_receipt_generation =
                transition.evidence.current_receipt.generation;
            let _ = authority.read_chunk(manifest.inode_id, &current_ref)?;
        } else {
            let _ = authority.read_chunk(manifest.inode_id, authenticated_ref)?;
        }
        entries.push(TransactionManifestEntry {
            role: TransactionManifestObjectRole::VersionedContentChunk,
            object_key: chunk_key,
            checksum: authenticated_ref.checksum,
        });
    }
    Ok(entries)
}

/// Load an authenticated committed state while durable removal or replacement
/// evidence keeps the predecessor member attached and allocation-fenced.
///
/// Ordinary recovery remains exact. This boundary admits only the one
/// evidence-bound transition that mounted device lifecycle owns: evacuation
/// or rebuild may advance a chunk's placement receipt while the authenticated
/// predecessor manifest retains the prior generation. Every successor receipt
/// must strictly read and validate the same chunk payload. Reconciliation is
/// copy-on-write, so this path never admits changed predecessor-manifest bytes
/// before its replacement root is durable.
fn load_state_from_transaction_pool_for_pending_device_lifecycle(
    pool: &Pool,
    dataset_id: DatasetId,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    let keyspace = FilesystemObjectKeyspace::new(dataset_id);
    let candidate =
        read_pool_transaction_candidate_objects(pool, root, root_authentication_key, keyspace)?;
    let superblock = decode_candidate_superblock(root, &candidate.superblock_bytes)?;
    let materialized = load_state_from_superblock_for_content_inspection(
        MetadataSource::Candidate(&candidate.objects),
        &superblock,
        root.transaction_id,
        &candidate.manifest.entries,
        keyspace,
    )?;

    let mut authenticated_content_checksums = BTreeMap::new();
    for entry in &candidate.manifest.entries {
        if entry.role != TransactionManifestObjectRole::VersionedContent {
            continue;
        }
        if authenticated_content_checksums
            .insert(entry.object_key, entry.checksum)
            .is_some()
        {
            return Err(FileSystemError::CorruptState {
                reason: "pending device lifecycle manifest repeats a versioned-content key",
            });
        }
    }

    validate_transaction_manifest_matches_loaded_state_with_content(
        MetadataSource::Candidate(&candidate.objects),
        root,
        &materialized,
        &candidate.manifest,
        &candidate.superblock_bytes,
        |inode| {
            pending_device_lifecycle_transaction_content_entries(
                pool,
                inode,
                keyspace,
                &authenticated_content_checksums,
            )
        },
        keyspace,
    )?;
    let mut state = materialized.state;
    state.set_inode_authority_dataset_id(*dataset_id.as_bytes());
    Ok(state)
}

fn pending_device_lifecycle_transaction_content_entries(
    pool: &Pool,
    inode: &InodeRecord,
    keyspace: FilesystemObjectKeyspace,
    authenticated_content_checksums: &BTreeMap<ObjectKey, IntegrityDigest64>,
) -> Result<Vec<TransactionManifestEntry>> {
    if inode.size == 0 {
        return Ok(Vec::new());
    }

    let logical_content_key = content_object_key_for_version(inode.inode_id, inode.data_version);
    let content_key = keyspace.scope(logical_content_key);
    let expected_checksum = authenticated_content_checksums
        .get(&content_key)
        .copied()
        .ok_or(FileSystemError::CorruptState {
        reason:
            "pending device lifecycle root is missing its authenticated content-manifest checksum",
    })?;
    let survivor =
        pool.get_with_device_lifecycle_survivor_receipt(DeviceIoClass::Data, content_key)?;
    let predecessor = if survivor
        .as_ref()
        .is_some_and(|(bytes, _)| checksum64(bytes) == expected_checksum)
    {
        None
    } else {
        pool.get_with_device_lifecycle_predecessor_receipt(DeviceIoClass::Data, content_key)?
    };
    let authenticated_bytes = survivor
        .as_ref()
        .filter(|(bytes, _)| checksum64(bytes) == expected_checksum)
        .map(|(bytes, _)| bytes.as_slice())
        .or_else(|| {
            predecessor
                .as_ref()
                .filter(|(bytes, _)| checksum64(bytes) == expected_checksum)
                .map(|(bytes, _)| bytes.as_slice())
        })
        .ok_or(FileSystemError::CorruptState {
            reason:
                "pending device lifecycle cannot recover the authenticated content-manifest bytes",
        })?;

    let authenticated_layout = crate::content::decode_content_layout(authenticated_bytes)?;
    crate::content::validate_content_layout(inode.inode_id, inode, &authenticated_layout)?;

    if survivor
        .as_ref()
        .is_some_and(|(bytes, _)| bytes.as_slice() != authenticated_bytes)
    {
        return Err(FileSystemError::CorruptState {
            reason: "pending device lifecycle changed authenticated predecessor-manifest bytes",
        });
    }
    let authenticated_manifest = match &authenticated_layout {
        ContentLayout::Inline(_) => None,
        ContentLayout::Chunked(manifest) => Some(manifest),
    };

    let mut entries = vec![TransactionManifestEntry {
        role: TransactionManifestObjectRole::VersionedContent,
        object_key: content_key,
        checksum: expected_checksum,
    }];
    if let Some(authenticated_manifest) = authenticated_manifest {
        for authenticated_ref in &authenticated_manifest.chunks {
            if authenticated_ref.is_hole() {
                continue;
            }
            let logical_chunk_key = content_chunk_object_key_for_version(
                authenticated_manifest.inode_id,
                authenticated_ref.data_version,
                authenticated_ref.chunk_index,
            );
            let chunk_key = keyspace.scope(logical_chunk_key);
            let survivor_chunk =
                pool.get_with_device_lifecycle_survivor_receipt(DeviceIoClass::Data, chunk_key)?;
            if let Some((bytes, receipt)) = survivor_chunk {
                let mut candidate = authenticated_ref.clone();
                candidate.placement_receipt_generation = receipt.generation;
                if receipt.generation == 0
                    || receipt.generation < authenticated_ref.placement_receipt_generation
                    || !crate::allocation::pending_device_lifecycle_chunk_payload_matches_ref(
                        pool,
                        &candidate,
                        logical_chunk_key,
                        &bytes,
                        keyspace,
                    )
                {
                    return Err(FileSystemError::CorruptState {
                        reason: "pending device lifecycle survivor receipt does not preserve authenticated content",
                    });
                }
            } else {
                let (bytes, receipt) = pool
                    .get_with_device_lifecycle_predecessor_receipt(
                        DeviceIoClass::Data,
                        chunk_key,
                    )?
                    .ok_or(FileSystemError::CorruptState {
                        reason:
                            "pending device lifecycle lost both predecessor and survivor chunk authority",
                    })?;
                if receipt.generation != authenticated_ref.placement_receipt_generation
                    || !crate::allocation::pending_device_lifecycle_chunk_payload_matches_ref(
                        pool,
                        authenticated_ref,
                        logical_chunk_key,
                        &bytes,
                        keyspace,
                    )
                {
                    return Err(FileSystemError::CorruptState {
                        reason: "pending device lifecycle predecessor receipt does not match authenticated content",
                    });
                }
            }
            entries.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::VersionedContentChunk,
                object_key: chunk_key,
                checksum: authenticated_ref.checksum,
            });
        }
    }
    Ok(entries)
}

// The signed superblock and manifest enumerate the immutable graph. Recovery
// loads the full metadata projection; the reclaim cursor checks it in slices.
pub(crate) fn read_pool_authenticated_transaction_manifest(
    pool: &Pool,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
) -> Result<(Vec<u8>, TransactionManifestRecord, Vec<ObjectKey>)> {
    read_authenticated_transaction_envelope(root, root_authentication_key, keyspace, |part, key| {
        read_pool_transaction_envelope_part(pool, part, key)
    })
}

fn read_pool_transaction_envelope_part(
    pool: &Pool,
    part: TransactionEnvelopePart,
    key: ObjectKey,
) -> Result<Option<Vec<u8>>> {
    match part {
        TransactionEnvelopePart::Superblock => {
            Ok(pool.get_requiring_placement_receipt(DeviceIoClass::Metadata, key)?)
        }
        TransactionEnvelopePart::Manifest | TransactionEnvelopePart::Page => Ok(pool
            .get_with_current_receipt(DeviceIoClass::Metadata, key)?
            .map(|(bytes, _)| bytes)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransactionEnvelopePart {
    Superblock,
    Manifest,
    Page,
}

/// Authenticate the root before reading any dependencies. The read source
/// owns receipt verification and work admission; refusal never falls back
/// to the Pool. The returned manifest authenticates the assembled bytes.
pub(crate) fn read_authenticated_transaction_envelope(
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
    mut read: impl FnMut(TransactionEnvelopePart, ObjectKey) -> Result<Option<Vec<u8>>>,
) -> Result<(Vec<u8>, TransactionManifestRecord, Vec<ObjectKey>)> {
    let (root_authentication, superblock_bytes, stored_manifest) =
        read_transaction_envelope_head(root, root_authentication_key, keyspace, &mut read)?;
    let manifest_page_keys = manifest_page_keys(
        keyspace,
        root.transaction_id,
        &stored_manifest,
        Some(root.manifest_entry_count),
    )?
    .map_or_else(Vec::new, |(_, keys)| keys.collect());
    let manifest_bytes = read_transaction_manifest_payload(
        keyspace,
        root.transaction_id,
        stored_manifest,
        Some(root.manifest_entry_count),
        |key| read(TransactionEnvelopePart::Page, key),
    )?;
    let manifest =
        validate_root_transaction_manifest_bytes(root, &root_authentication, &manifest_bytes)?;

    Ok((superblock_bytes, manifest, manifest_page_keys))
}

fn read_transaction_envelope_head(
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
    mut read: impl FnMut(TransactionEnvelopePart, ObjectKey) -> Result<Option<Vec<u8>>>,
) -> Result<(RootAuthenticationRecord, Vec<u8>, Vec<u8>)> {
    let root_authentication = validate_root_authentication_record(root, root_authentication_key)?;
    if !root.has_manifest() {
        return Err(FileSystemError::CorruptState {
            reason: "canonical Pool recovery requires a manifest-backed filesystem root",
        });
    }

    let superblock_key = keyspace.transaction_superblock(root.transaction_id);
    let superblock_bytes = read(TransactionEnvelopePart::Superblock, superblock_key)?.ok_or(
        FileSystemError::CorruptState {
            reason: "canonical filesystem root has no receipt-backed transaction superblock",
        },
    )?;
    if checksum64(&superblock_bytes) != root.superblock_checksum
        || root_authentication_digest(ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN, &superblock_bytes)
            != root_authentication.superblock_digest
    {
        return Err(FileSystemError::CorruptState {
            reason: "canonical transaction superblock does not match its authenticated root",
        });
    }

    let manifest_key = keyspace.transaction_manifest(root.transaction_id);
    let stored_manifest = read(TransactionEnvelopePart::Manifest, manifest_key)?.ok_or(
        FileSystemError::CorruptState {
            reason: "canonical filesystem root has no receipt-backed transaction manifest",
        },
    )?;
    Ok((root_authentication, superblock_bytes, stored_manifest))
}

fn read_pool_transaction_candidate_objects(
    pool: &Pool,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
) -> Result<TransactionCandidateObjects> {
    read_pool_transaction_candidate_objects_with_metadata(
        pool, root, root_authentication_key, keyspace, TransactionMetadataRead::Recovery,
    )
}

fn read_pool_transaction_candidate_objects_with_metadata(
    pool: &Pool,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
    metadata: TransactionMetadataRead,
) -> Result<TransactionCandidateObjects> {
    let strict_read = |read: ScrubMetadataRead, key| -> Result<_> {
        let read = read(pool, DeviceIoClass::Metadata, key)?;
        Ok(read.map(|(bytes, _)| bytes))
    };
    let (superblock_bytes, manifest, manifest_page_keys) = match metadata {
        TransactionMetadataRead::Recovery => {
            read_pool_authenticated_transaction_manifest(pool, root, root_authentication_key, keyspace)?
        }
        TransactionMetadataRead::Scrub(read) => read_authenticated_transaction_envelope(
            root, root_authentication_key, keyspace, |_, key| strict_read(read, key),
        )?,
    };
    let superblock_key = keyspace.transaction_superblock(root.transaction_id);
    let mut objects = BTreeMap::new();
    objects.insert(superblock_key, superblock_bytes.clone());
    let read = |entry: &TransactionManifestEntry| match metadata {
        TransactionMetadataRead::Recovery => validate_pool_transaction_metadata_entry(pool, entry, root, keyspace),
        TransactionMetadataRead::Scrub(read) => validate_pool_transaction_metadata_entry_with(
            entry, root, keyspace, |key, reason| strict_read(read, key)?.ok_or(FileSystemError::CorruptState { reason }),
        ),
    };
    let mut accept = |key, bytes| {
        // Manifest decode has already rejected repeated keys.
        objects.insert(key, bytes);
    };
    let parallel = match metadata {
        TransactionMetadataRead::Recovery => transaction_metadata_read_workers(pool, manifest.entries.len())
            .and_then(|workers| Some((workers, pool.singleton_metadata_read_probe()?))),
        TransactionMetadataRead::Scrub(_) => None,
    };
    if let Some(((workers, _permit), probe)) = parallel {
        let checked = |entry: &TransactionManifestEntry| {
            validate_pool_transaction_metadata_entry_with(entry, root, keyspace, |key, reason| {
                probe(key).ok_or(FileSystemError::CorruptState { reason })
            })
        };
        read_transaction_metadata_windows(&workers, &manifest.entries, checked, read, accept)?;
    } else {
        for entry in &manifest.entries {
            if let Some(bytes) = read(entry)? {
                accept(entry.object_key, bytes);
            }
        }
    }

    Ok(TransactionCandidateObjects {
        superblock_bytes,
        manifest,
        manifest_page_keys,
        objects,
    })
}

const TRANSACTION_METADATA_READ_WINDOW: usize = 64;

fn transaction_metadata_read_workers(
    pool: &Pool,
    entry_count: usize,
) -> Option<(rayon::ThreadPool, tidefs_local_object_store::worker_budget::WorkerPermit)> {
    if entry_count < 2 * TRANSACTION_METADATA_READ_WINDOW
        || !pool.has_single_raw_checkpoint_inventory()
    {
        return None;
    }
    let budget = pool.worker_budget();
    let count = budget.limit(std::thread::available_parallelism().ok()?.get().min(4));
    if count < 2 {
        return None;
    }
    let permit = budget.try_reserve(count)?;
    let workers = rayon::ThreadPoolBuilder::new()
        .num_threads(count)
        .thread_name(|id| format!("tidefs-cold-meta-{id}"))
        .build()
        .ok()?;
    Some((workers, permit))
}

fn read_transaction_metadata_windows(
    workers: &rayon::ThreadPool,
    entries: &[TransactionManifestEntry],
    read: impl Fn(&TransactionManifestEntry) -> Result<Option<Vec<u8>>> + Sync,
    fallback: impl Fn(&TransactionManifestEntry) -> Result<Option<Vec<u8>>>,
    mut accept: impl FnMut(ObjectKey, Vec<u8>),
) -> Result<()> {
    // Indexed parallel iteration retains the authenticated row order. Join
    // before accepting any result so a later refusal cannot mask the first.
    let mut checked = Vec::new();
    for window in entries.chunks(TRANSACTION_METADATA_READ_WINDOW) {
        workers.install(|| window.par_iter().map(&read).collect_into_vec(&mut checked));
        for (entry, result) in window.iter().zip(checked.drain(..)) {
            let checked = result.or_else(|_| fallback(entry))?;
            if let Some(bytes) = checked {
                accept(entry.object_key, bytes);
            }
        }
    }
    Ok(())
}

fn validate_pool_transaction_metadata_entry(
    pool: &Pool,
    entry: &TransactionManifestEntry,
    root: &RootCommitRecord,
    keyspace: FilesystemObjectKeyspace,
) -> Result<Option<Vec<u8>>> {
    validate_pool_transaction_metadata_entry_with(entry, root, keyspace, |key, reason| {
        read_pool_transaction_object(pool, key, reason)
    })
}

fn validate_pool_transaction_metadata_entry_with(
    entry: &TransactionManifestEntry,
    root: &RootCommitRecord,
    keyspace: FilesystemObjectKeyspace,
    read: impl FnOnce(ObjectKey, &'static str) -> Result<Vec<u8>>,
) -> Result<Option<Vec<u8>>> {
    let superblock_key = keyspace.transaction_superblock(root.transaction_id);
    match entry.role {
        TransactionManifestObjectRole::TransactionSuperblock => {
            if entry.object_key != superblock_key || entry.checksum != root.superblock_checksum {
                return Err(FileSystemError::CorruptState {
                    reason: "canonical manifest superblock entry does not match its root",
                });
            }
            Ok(None)
        }
        TransactionManifestObjectRole::TransactionInode
        | TransactionManifestObjectRole::TransactionDirectory
            | TransactionManifestObjectRole::DirectoryPage
        | TransactionManifestObjectRole::TransactionSnapshotCatalogEntry
        | TransactionManifestObjectRole::TransactionExtentMap => {
            // Recovery inserts the superblock even when not explicitly listed.
            // A differently typed entry cannot replace that implicit object.
            if entry.object_key == superblock_key {
                return Err(FileSystemError::CorruptState {
                    reason: "canonical manifest repeats a transaction metadata object key",
                });
            }
            let bytes = read(entry.object_key, "canonical manifest metadata object has no Pool placement receipt")?;
            if checksum64(&bytes) != entry.checksum {
                return Err(FileSystemError::CorruptState {
                    reason: "canonical manifest metadata object checksum mismatch",
                });
            }
            Ok(Some(bytes))
        }
        TransactionManifestObjectRole::VersionedContent
        | TransactionManifestObjectRole::VersionedContentChunk => Ok(None),
    }
}

fn read_pool_transaction_object(
    pool: &Pool,
    key: ObjectKey,
    missing_reason: &'static str,
) -> Result<Vec<u8>> {
    pool.get_requiring_placement_receipt(DeviceIoClass::Metadata, key)?
        .ok_or(FileSystemError::CorruptState {
            reason: missing_reason,
        })
}

fn read_candidate_object_by_checksum(
    store: &LocalObjectStore,
    supporting_store_indices: &BTreeSet<usize>,
    key: ObjectKey,
    expected_checksum: IntegrityDigest64,
    expected_authentication: Option<(&'static [u8], RootAuthenticationDigest)>,
    missing_reason: &'static str,
) -> Result<Vec<u8>> {
    let locations_by_store = store.version_locations_across_stores(key);
    let mut first_io_error = None;
    for store_index in supporting_store_indices.iter().copied() {
        let Some(locations) = locations_by_store.get(store_index) else {
            continue;
        };
        for location in locations.iter().rev().copied() {
            match store.read_location_from_store(store_index, location) {
                Ok(bytes) if checksum64(&bytes) == expected_checksum => {
                    if expected_authentication.is_some_and(|(domain, expected_digest)| {
                        root_authentication_digest(domain, &bytes) != expected_digest
                    }) {
                        continue;
                    }
                    return Ok(bytes);
                }
                Ok(_) => {}
                Err(error) if is_skippable_store_error(&error) => {}
                Err(error) if is_candidate_local_store_io(&error) => {
                    if first_io_error.is_none() {
                        first_io_error = Some(error);
                    }
                }
                Err(error) => return Err(FileSystemError::from(error)),
            }
        }
    }
    if let Some(error) = first_io_error {
        return Err(FileSystemError::from(error));
    }
    Err(FileSystemError::CorruptState {
        reason: missing_reason,
    })
}

struct TransactionCandidateObjects {
    superblock_bytes: Vec<u8>,
    manifest: TransactionManifestRecord,
    manifest_page_keys: Vec<ObjectKey>,
    objects: BTreeMap<ObjectKey, Vec<u8>>,
}

fn read_candidate_transaction_manifest(
    store: &LocalObjectStore,
    supporting_store_indices: &BTreeSet<usize>,
    key: ObjectKey,
    root: &RootCommitRecord,
    authentication: &RootAuthenticationRecord,
) -> Result<(TransactionManifestRecord, Vec<ObjectKey>)> {
    if !manifest_requires_pages(root.manifest_entry_count) {
        let bytes = read_candidate_object_by_checksum(
            store,
            supporting_store_indices,
            key,
            root.manifest_checksum,
            Some((
                ROOT_AUTHENTICATION_MANIFEST_DOMAIN,
                authentication.manifest_digest,
            )),
            "root candidate has no authenticated transaction manifest on its supporting stores",
        )?;
        return Ok((
            validate_root_transaction_manifest_bytes(root, authentication, &bytes)?,
            Vec::new(),
        ));
    }
    let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
    let mut first_io = None;
    let locations = store.version_locations_across_stores(key);
    for &index in supporting_store_indices {
        let Some(location) = locations.get(index).and_then(|versions| versions.last()) else {
            continue;
        };
        let marker = match store.read_location_from_store(index, *location) {
            Ok(bytes) => bytes,
            Err(error) if is_skippable_store_error(&error) => continue,
            Err(error) if is_candidate_local_store_io(&error) => {
                first_io.get_or_insert(FileSystemError::from(error));
                continue;
            }
            Err(error) => return Err(FileSystemError::from(error)),
        };
        let Ok(Some((_, pages))) = manifest_page_keys(
            keyspace,
            root.transaction_id,
            &marker,
            Some(root.manifest_entry_count),
        ) else {
            continue;
        };
        // A single supporting replica must supply the entire candidate.
        // Don't combine unverified pages across replicas.
        let result = read_transaction_manifest_payload(
            keyspace,
            root.transaction_id,
            marker,
            Some(root.manifest_entry_count),
            |page| {
                let locations = store.version_locations_across_stores(page);
                let Some(location) = locations.get(index).and_then(|versions| versions.last())
                else {
                    return Ok(None);
                };
                Ok(Some(store.read_location_from_store(index, *location)?))
            },
        )
        .and_then(|bytes| validate_root_transaction_manifest_bytes(root, authentication, &bytes));
        match result {
            Ok(manifest) => return Ok((manifest, pages.collect())),
            Err(error) if is_skippable_recovery_error(&error) => {}
            Err(FileSystemError::Store(error)) if is_candidate_local_store_io(&error) => {
                first_io.get_or_insert(FileSystemError::from(error));
            }
            Err(error) => return Err(error),
        }
    }
    Err(first_io.unwrap_or(FileSystemError::CorruptState {
        reason: "root candidate has no authenticated transaction manifest on its supporting stores",
    }))
}

fn read_transaction_candidate_objects(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    supporting_store_indices: &BTreeSet<usize>,
    root_authentication_key: RootAuthenticationKey,
) -> Result<TransactionCandidateObjects> {
    // Reject an unauthenticated root before it can influence metadata I/O or
    // the error selected for fallback.
    let root_authentication = validate_root_authentication_record(root, root_authentication_key)?;
    if !root.has_manifest() {
        return Err(FileSystemError::CorruptState {
            reason: "candidate recovery requires a manifest-backed committed root",
        });
    }

    let superblock_key = transaction_superblock_object_key(root.transaction_id);
    let superblock_bytes = read_candidate_object_by_checksum(
        store,
        supporting_store_indices,
        superblock_key,
        root.superblock_checksum,
        Some((
            ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN,
            root_authentication.superblock_digest,
        )),
        "root candidate has no authenticated transaction superblock on its supporting stores",
    )?;
    let manifest_key = transaction_manifest_object_key(root.transaction_id);
    let (manifest, manifest_page_keys) = read_candidate_transaction_manifest(
        store,
        supporting_store_indices,
        manifest_key,
        root,
        &root_authentication,
    )?;

    let mut objects = BTreeMap::new();
    objects.insert(superblock_key, superblock_bytes.clone());
    for entry in &manifest.entries {
        match entry.role {
            TransactionManifestObjectRole::TransactionSuperblock => {
                if entry.object_key != superblock_key || entry.checksum != root.superblock_checksum
                {
                    return Err(FileSystemError::CorruptState {
                        reason: "candidate manifest superblock entry does not match its root",
                    });
                }
            }
            TransactionManifestObjectRole::TransactionInode
            | TransactionManifestObjectRole::TransactionDirectory
            | TransactionManifestObjectRole::DirectoryPage
            | TransactionManifestObjectRole::TransactionSnapshotCatalogEntry
            | TransactionManifestObjectRole::TransactionExtentMap => {
                let bytes = read_candidate_object_by_checksum(
                    store,
                    supporting_store_indices,
                    entry.object_key,
                    entry.checksum,
                    None,
                    "candidate manifest object is absent from its supporting stores",
                )?;
                if objects.insert(entry.object_key, bytes).is_some() {
                    return Err(FileSystemError::CorruptState {
                        reason: "candidate manifest repeats a transaction metadata object key",
                    });
                }
            }
            TransactionManifestObjectRole::VersionedContent
            | TransactionManifestObjectRole::VersionedContentChunk => {}
        }
    }

    Ok(TransactionCandidateObjects {
        superblock_bytes,
        manifest,
        manifest_page_keys,
        objects,
    })
}

fn decode_candidate_superblock(
    root: &RootCommitRecord,
    superblock_bytes: &[u8],
) -> Result<SuperblockRecord> {
    let superblock = decode_superblock(superblock_bytes)?;
    validate_superblock_format_compatibility(&superblock)?;
    if superblock.generation != root.generation
        || superblock.next_inode_id != root.next_inode_id
        || superblock.inode_count != root.inode_count
    {
        return Err(FileSystemError::CorruptState {
            reason: "candidate transaction superblock does not match root commit",
        });
    }
    Ok(superblock)
}

fn load_state_from_transaction_store_candidate(
    store: &mut LocalObjectStore,
    root: &RootCommitRecord,
    supporting_store_indices: &BTreeSet<usize>,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    let candidate = read_transaction_candidate_objects(
        store,
        root,
        supporting_store_indices,
        root_authentication_key,
    )?;
    let superblock = decode_candidate_superblock(root, &candidate.superblock_bytes)?;
    let materialized = load_state_from_superblock_with_content_validation(
        MetadataSource::Candidate(&candidate.objects),
        &superblock,
        Some(root.transaction_id),
        Some(store),
        Some(&candidate.manifest.entries),
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )?;
    validate_transaction_manifest_matches_loaded_state_with_content(
        MetadataSource::Candidate(&candidate.objects),
        root,
        &materialized,
        &candidate.manifest,
        &candidate.superblock_bytes,
        |inode| transaction_manifest_entries_for_existing_content(store, inode),
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )?;
    Ok(materialized.state)
}

fn load_state_from_transaction_pool_candidate(
    pool: &Pool,
    root: &RootCommitRecord,
    supporting_store_indices: &BTreeSet<usize>,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    let candidate = read_transaction_candidate_objects(
        pool.raw_primary_store(),
        root,
        supporting_store_indices,
        root_authentication_key,
    )?;
    let superblock = decode_candidate_superblock(root, &candidate.superblock_bytes)?;
    let materialized = load_state_from_superblock_for_content_inspection(
        MetadataSource::Candidate(&candidate.objects),
        &superblock,
        root.transaction_id,
        &candidate.manifest.entries,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )?;
    validate_transaction_manifest_matches_loaded_state_pool(
        pool,
        root,
        &materialized,
        &candidate.manifest,
        &candidate.superblock_bytes,
        &candidate.objects,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )?;
    Ok(materialized.state)
}

fn load_state_from_transaction_for_content_inspection(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FileSystemState> {
    load_state_from_transaction_for_content_inspection_in_keyspace(
        store,
        root,
        root_authentication_key,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

fn load_state_from_transaction_for_content_inspection_in_keyspace(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    keyspace: FilesystemObjectKeyspace,
) -> Result<FileSystemState> {
    load_state_from_transaction_with_manifest_validation_in_keyspace(
        store,
        root,
        root_authentication_key,
        false,
        keyspace,
    )
}

fn load_state_from_transaction_with_manifest_validation(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    validate_manifest_against_loaded_state: bool,
) -> Result<FileSystemState> {
    load_state_from_transaction_with_manifest_validation_in_keyspace(
        store,
        root,
        root_authentication_key,
        validate_manifest_against_loaded_state,
        FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID),
    )
}

fn load_state_from_transaction_with_manifest_validation_in_keyspace(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    root_authentication_key: RootAuthenticationKey,
    validate_manifest_against_loaded_state: bool,
    keyspace: FilesystemObjectKeyspace,
) -> Result<FileSystemState> {
    let superblock_bytes = store
        .get(keyspace.transaction_superblock(root.transaction_id))?
        .ok_or(FileSystemError::CorruptState {
            reason: "root commit references a missing transaction superblock",
        })?;
    let actual = checksum64(&superblock_bytes);
    if actual != root.superblock_checksum {
        return Err(FileSystemError::CorruptState {
            reason: "transaction superblock checksum does not match root commit",
        });
    }
    let root_authentication = validate_root_authentication_record(root, root_authentication_key)?;
    let actual_superblock_digest =
        root_authentication_digest(ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN, &superblock_bytes);
    if actual_superblock_digest != root_authentication.superblock_digest {
        return Err(FileSystemError::CorruptState {
            reason: "transaction superblock digest does not match root authentication record",
        });
    }
    let manifest = if root.has_manifest() {
        Some(validate_root_transaction_manifest_in_keyspace(
            store,
            root,
            &superblock_bytes,
            &root_authentication,
            keyspace,
        )?)
    } else {
        if !root_authentication.manifest_digest.is_zero() {
            return Err(FileSystemError::CorruptState {
                reason: "root authentication manifest digest is non-zero for a root without a transaction manifest",
            });
        }
        None
    };
    let superblock = decode_superblock(&superblock_bytes)?;
    validate_superblock_format_compatibility(&superblock)?;
    if superblock.generation != root.generation
        || superblock.next_inode_id != root.next_inode_id
        || superblock.inode_count != root.inode_count
    {
        return Err(FileSystemError::CorruptState {
            reason: "transaction superblock does not match root commit",
        });
    }
    let materialized = if validate_manifest_against_loaded_state {
        load_state_from_superblock_with_content_validation(
            MetadataSource::RawRecovery(store),
            &superblock,
            Some(root.transaction_id),
            Some(store),
            manifest.as_ref().map(|manifest| manifest.entries.as_slice()),
            keyspace,
        )?
    } else {
        let manifest = manifest.as_ref().ok_or(FileSystemError::CorruptState {
            reason: "content inspection requires a manifest-backed committed root",
        })?;
        load_state_from_superblock_for_content_inspection(
            MetadataSource::RawRecovery(store),
            &superblock,
            root.transaction_id,
            &manifest.entries,
            keyspace,
        )?
    };
    if validate_manifest_against_loaded_state {
        if let Some(manifest) = manifest {
            validate_transaction_manifest_matches_loaded_state_in_keyspace(
                store,
                root,
                &materialized,
                &manifest,
                &superblock_bytes,
                keyspace,
            )?;
        }
    }
    Ok(materialized.state)
}

fn validate_root_transaction_manifest_in_keyspace(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    _superblock_bytes: &[u8],
    root_authentication: &RootAuthenticationRecord,
    keyspace: FilesystemObjectKeyspace,
) -> Result<TransactionManifestRecord> {
    let key = keyspace.transaction_manifest(root.transaction_id);
    let stored = store.get(key)?.ok_or(FileSystemError::CorruptState {
        reason: "root commit references a missing transaction manifest",
    })?;
    let manifest_bytes = read_transaction_manifest_payload(
        keyspace,
        root.transaction_id,
        stored,
        Some(root.manifest_entry_count),
        |page| Ok(store.get(page)?),
    )?;
    validate_root_transaction_manifest_bytes(root, root_authentication, &manifest_bytes)
}

fn validate_root_transaction_manifest_bytes(
    root: &RootCommitRecord,
    root_authentication: &RootAuthenticationRecord,
    manifest_bytes: &[u8],
) -> Result<TransactionManifestRecord> {
    let actual_manifest_checksum = checksum64(&manifest_bytes);
    if actual_manifest_checksum != root.manifest_checksum {
        return Err(FileSystemError::CorruptState {
            reason: "transaction manifest checksum does not match root commit",
        });
    }
    let actual_manifest_digest =
        root_authentication_digest(ROOT_AUTHENTICATION_MANIFEST_DOMAIN, &manifest_bytes);
    if actual_manifest_digest != root_authentication.manifest_digest {
        return Err(FileSystemError::CorruptState {
            reason: "transaction manifest digest does not match root authentication record",
        });
    }
    let manifest = decode_transaction_manifest(&manifest_bytes)?;
    validate_root_transaction_manifest_record(root, &manifest)?;
    Ok(manifest)
}

pub(crate) fn validate_root_transaction_manifest_record(
    root: &RootCommitRecord,
    manifest: &TransactionManifestRecord,
) -> Result<()> {
    if manifest.transaction_id != root.transaction_id
        || manifest.generation != root.generation
        || manifest.entries.len() as u64 != root.manifest_entry_count
    {
        return Err(FileSystemError::CorruptState {
            reason: "transaction manifest does not match root commit",
        });
    }
    Ok(())
}

fn validate_transaction_manifest_matches_loaded_state_in_keyspace(
    store: &LocalObjectStore,
    root: &RootCommitRecord,
    materialized: &MaterializedFilesystem,
    manifest: &TransactionManifestRecord,
    superblock_bytes: &[u8],
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    validate_transaction_manifest_matches_loaded_state_with_content(
        MetadataSource::RawRecovery(store),
        root,
        materialized,
        manifest,
        superblock_bytes,
        |inode| transaction_manifest_entries_for_existing_content(store, inode),
        keyspace,
    )
}

fn validate_transaction_manifest_matches_loaded_state_pool(
    pool: &Pool,
    root: &RootCommitRecord,
    materialized: &MaterializedFilesystem,
    manifest: &TransactionManifestRecord,
    superblock_bytes: &[u8],
    candidate_objects: &BTreeMap<ObjectKey, Vec<u8>>,
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    let workers = crate::content::ContentVerificationWorkers::new(pool.worker_budget().clone());
    validate_transaction_manifest_matches_loaded_state_with_content(
        MetadataSource::Candidate(candidate_objects),
        root,
        materialized,
        manifest,
        superblock_bytes,
        |inode| {
            transaction_manifest_entries_for_pool_content_in_keyspace(
                pool, inode, keyspace, &workers,
            )
        },
        keyspace,
    )
}

fn validate_transaction_manifest_matches_loaded_state_with_content(
    metadata: MetadataSource<'_>,
    root: &RootCommitRecord,
    materialized: &MaterializedFilesystem,
    manifest: &TransactionManifestRecord,
    superblock_bytes: &[u8],
    mut content_entries: impl FnMut(&InodeRecord) -> Result<Vec<TransactionManifestEntry>>,
    keyspace: FilesystemObjectKeyspace,
) -> Result<()> {
    let state = &materialized.state;
    let mut expected = Vec::new();
    let mut previous_inode_key = None;
    for inode in state.inodes.values() {
        if inode.is_file_like() {
            expected.extend(content_entries(inode)?);
        }

        let inode_key = *state.committed_inode_keys.get(&inode.inode_id).ok_or(
            FileSystemError::CorruptState {
                reason: "transaction manifest validation expected a missing inode object",
            },
        )?;
        if previous_inode_key != Some(inode_key) {
            let inode_bytes = metadata.read(inode_key)?.ok_or(
                FileSystemError::CorruptState {
                    reason: "transaction manifest validation expected a missing inode object",
                },
            )?;
            expected.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::TransactionInode,
                object_key: inode_key,
                checksum: checksum64(&inode_bytes),
            });
        }
        previous_inode_key = Some(inode_key);

        if inode.carries_child_namespace() {
            if let Some(rows) = materialized.candidate_directory_rows.as_ref() {
                let (root_entry, pages) = rows.get(&inode.inode_id).ok_or(
                    FileSystemError::CorruptState {
                        reason: "materialized directory is missing its manifest rows",
                    },
                )?;
                expected.push(root_entry.clone());
                expected.extend_from_slice(pages);
                continue;
            }
            // Legacy raw reads did not start from captured candidate bytes.
            let directory_key = *state.committed_directory_keys.get(&inode.inode_id).ok_or(
                FileSystemError::CorruptState {
                    reason: "transaction manifest validation expected a missing directory object",
                },
            )?;
            let directory_bytes = metadata.read(directory_key)?
                .ok_or(FileSystemError::CorruptState {
                reason: "transaction manifest validation expected a missing directory object",
            })?;
            let directory =
                state
                    .directories
                    .get(&inode.inode_id)
                    .ok_or(FileSystemError::CorruptState {
                        reason: "loaded directory inode has no directory table",
                    })?;
            let (checked, pages) = load_directory(
                inode, &directory_bytes, root.transaction_id, keyspace,
                |key| directory_page_bytes(metadata, key),
            )?;
            if checked != *directory {
                return Err(FileSystemError::CorruptState {
                    reason: "transaction manifest directory object does not match loaded state",
                });
            }
            expected.push(TransactionManifestEntry {
                role: TransactionManifestObjectRole::TransactionDirectory,
                object_key: directory_key,
                checksum: checksum64(&directory_bytes),
            });
            expected.extend(pages);
        }
    }

    // v3+: extent map entries — read from the actual manifest and
    // add them to the expected set.  During mount, extent maps are loaded
    // in load_state_from_superblock once they are tracked in FileSystemState.
    for entry in &manifest.entries {
        if entry.role == TransactionManifestObjectRole::TransactionExtentMap {
            if let Some(ext_bytes) =
                metadata.read(entry.object_key)?
            {
                expected.push(TransactionManifestEntry {
                    role: TransactionManifestObjectRole::TransactionExtentMap,
                    object_key: entry.object_key,
                    checksum: checksum64(&ext_bytes),
                });
            }
        }
    }
    expected.push(TransactionManifestEntry {
        role: TransactionManifestObjectRole::TransactionSuperblock,
        object_key: keyspace.transaction_superblock(root.transaction_id),
        checksum: checksum64(superblock_bytes),
    });

    // v3+: snapshot catalog entries
    for snapshot in state.snapshots.values() {
        let snap_key = keyspace.transaction_snapshot(root.transaction_id, &snapshot.name);
        let snap_bytes = metadata.read(snap_key)?.ok_or(
            FileSystemError::CorruptState {
                reason: "transaction manifest validation expected a missing snapshot catalog entry",
            },
        )?;
        expected.push(TransactionManifestEntry {
            role: TransactionManifestObjectRole::TransactionSnapshotCatalogEntry,
            object_key: snap_key,
            checksum: checksum64(&snap_bytes),
        });
    }

    if manifest.entries != expected {
        return Err(FileSystemError::CorruptState {
            reason: "transaction manifest does not exactly match the loaded committed root",
        });
    }
    Ok(())
}

/// Find the transaction key where an inode object currently resides,
/// scanning backwards from `transaction_id`. Needed because dirty-only
/// commits reference older transaction keys for clean inodes.
fn find_inode_key(
    store: &LocalObjectStore,
    transaction_id: u64,
    inode_id: InodeId,
    keyspace: FilesystemObjectKeyspace,
) -> Option<ObjectKey> {
    let mut tx = transaction_id;
    while tx >= ROOT_COMMIT_MIN_TRANSACTION_ID {
        let key = keyspace.transaction_inode(tx, inode_id);
        if store.get(key).ok()?.is_some() {
            return Some(key);
        }
        if tx == 1 {
            break;
        }
        tx -= 1;
    }
    None
}

/// Find the transaction key where a directory object currently resides,
/// scanning backwards from `transaction_id`.
fn find_directory_key(
    store: &LocalObjectStore,
    transaction_id: u64,
    inode_id: InodeId,
    keyspace: FilesystemObjectKeyspace,
) -> Option<ObjectKey> {
    let mut tx = transaction_id;
    while tx >= ROOT_COMMIT_MIN_TRANSACTION_ID {
        let key = keyspace.transaction_directory(tx, inode_id);
        if store.get(key).ok()?.is_some() {
            return Some(key);
        }
        if tx == 1 {
            break;
        }
        tx -= 1;
    }
    None
}

/// Candidate metadata cannot consult a Store for an omitted object.
#[derive(Clone, Copy)]
enum MetadataSource<'a> {
    Candidate(&'a BTreeMap<ObjectKey, Vec<u8>>),
    RawRecovery(&'a LocalObjectStore),
}

impl<'a> MetadataSource<'a> {
    fn read(self, key: ObjectKey) -> Result<Option<Cow<'a, [u8]>>> {
        match self {
            Self::Candidate(objects) => Ok(objects.get(&key).map(|bytes| Cow::Borrowed(bytes.as_slice()))),
            Self::RawRecovery(store) => Ok(store.get(key)?.map(Cow::Owned)),
        }
    }

    fn raw_store(self) -> Result<&'a LocalObjectStore> {
        match self {
            Self::RawRecovery(store) => Ok(store),
            Self::Candidate(_) => Err(FileSystemError::CorruptState {
                reason: "candidate metadata requires an authenticated manifest",
            }),
        }
    }
}

fn directory_page_bytes<'a>(
    metadata: MetadataSource<'a>,
    key: ObjectKey,
) -> Result<Cow<'a, [u8]>> {
    metadata.read(key)?.ok_or(FileSystemError::CorruptState {
        reason: "directory root references a page absent from the candidate",
    })
}

fn manifest_namespace_rows(
    metadata: MetadataSource<'_>,
    entries: &[TransactionManifestEntry],
) -> Result<(BTreeMap<InodeId, (ObjectKey, InodeRecord)>, BTreeMap<InodeId, ObjectKey>)> {
    let mut inode_rows = BTreeMap::new();
    let mut directory_keys = BTreeMap::new();
    let duplicate = || FileSystemError::CorruptState {
        reason: "transaction manifest contains duplicate namespace objects for an inode",
    };
    for entry in entries.iter().filter(|entry| matches!(entry.role,
        TransactionManifestObjectRole::TransactionInode | TransactionManifestObjectRole::TransactionDirectory)) {
        let bytes = metadata.read(entry.object_key)?.ok_or(
            FileSystemError::CorruptState { reason: "transaction manifest references a missing namespace object" },
        )?;
        if checksum64(&bytes) != entry.checksum {
            return Err(FileSystemError::CorruptState {
                reason: "transaction manifest namespace object checksum mismatch",
            });
        }
        if entry.role == TransactionManifestObjectRole::TransactionInode {
            for inode in crate::transaction_inodes::decode_object(&bytes)? {
                if inode_rows.insert(inode.inode_id, (entry.object_key, inode)).is_some() {
                    return Err(duplicate());
                }
            }
        } else if directory_keys.insert(directory_inode(&bytes)?, entry.object_key).is_some() {
            return Err(duplicate());
        }
    }
    Ok((inode_rows, directory_keys))
}

fn manifest_snapshot_records(
    metadata: MetadataSource<'_>,
    entries: &[TransactionManifestEntry],
) -> Result<BTreeMap<Vec<u8>, SnapshotRecord>> {
    let mut snapshots = BTreeMap::new();
    for entry in entries {
        if entry.role != TransactionManifestObjectRole::TransactionSnapshotCatalogEntry {
            continue;
        }
        let bytes = metadata.read(entry.object_key)?.ok_or(
            FileSystemError::CorruptState {
                reason: "manifest references missing snapshot catalog entry",
            },
        )?;
        if checksum64(&bytes) != entry.checksum {
            return Err(FileSystemError::CorruptState {
                reason: "transaction manifest snapshot object checksum mismatch",
            });
        }
        let snapshot = decode_snapshot_record(&bytes)?;
        if snapshots.insert(snapshot.name.clone(), snapshot).is_some() {
            return Err(FileSystemError::Decode {
                object: "local filesystem superblock",
                reason: "duplicate snapshot name",
            });
        }
    }
    Ok(snapshots)
}

fn manifest_extent_maps(
    metadata: MetadataSource<'_>,
    entries: &[TransactionManifestEntry],
    transaction_id: u64,
    inodes: &BTreeMap<InodeId, InodeRecord>,
    keyspace: FilesystemObjectKeyspace,
) -> Result<crate::transaction_extent_map::LoadedMaps> {
    crate::transaction_extent_map::load_records(entries, transaction_id, keyspace, inodes, |key| {
        metadata.read(key)?
            .map(Cow::into_owned)
            .ok_or(FileSystemError::CorruptState {
                reason: "transaction manifest references a missing extent map",
            })
    })
}

type DirectoryManifestRows = (TransactionManifestEntry, Vec<TransactionManifestEntry>);

struct MaterializedFilesystem {
    state: FileSystemState,
    // Only present for one immutable, fully read candidate. The same decode
    // supplies these ordered rows and the exact installed directory tree.
    candidate_directory_rows: Option<BTreeMap<InodeId, DirectoryManifestRows>>,
}

fn load_state_from_superblock_for_content_inspection(
    metadata: MetadataSource<'_>,
    superblock: &SuperblockRecord,
    transaction_id: u64,
    manifest_entries: &[TransactionManifestEntry],
    keyspace: FilesystemObjectKeyspace,
) -> Result<MaterializedFilesystem> {
    load_state_from_superblock_with_content_validation(
        metadata,
        superblock,
        Some(transaction_id),
        None,
        Some(manifest_entries),
        keyspace,
    )
}

fn load_state_from_superblock_with_content_validation(
    metadata: MetadataSource<'_>,
    superblock: &SuperblockRecord,
    transaction_id: Option<u64>,
    content_store: Option<&LocalObjectStore>,
    manifest_entries: Option<&[TransactionManifestEntry]>,
    keyspace: FilesystemObjectKeyspace,
) -> Result<MaterializedFilesystem> {
    let (mut manifest_inode_rows, manifest_directory_keys) = manifest_entries
        .map(|entries| manifest_namespace_rows(metadata, entries))
        .transpose()?
        .map_or((None, None), |(inode_keys, directory_keys)| {
            (Some(inode_keys), Some(directory_keys))
        });
    let mut known_inode_ids = BTreeSet::new();
    let mut inodes = BTreeMap::new();
    let mut inode_keys = BTreeMap::new();
    let mut directories = BTreeMap::new();
    let mut candidate_directory_rows = matches!(metadata, MetadataSource::Candidate(_)).then(BTreeMap::new);
    for (word_idx, word) in superblock.inode_allocation_bitmap.iter().enumerate() {
        let mut bits = *word;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let inode_id = InodeId::new((word_idx * 64 + bit as usize + 1) as u64);
            known_inode_ids.insert(inode_id);
            let inode = if let Some(rows) = manifest_inode_rows.as_mut() {
                let (key, inode) = rows.remove(&inode_id).ok_or(FileSystemError::CorruptState {
                    reason: "superblock references an inode id not present in the manifest",
                })?;
                inode_keys.insert(inode_id, key);
                inode
            } else {
                let store = metadata.raw_store()?;
                let key = transaction_id.and_then(|tx| find_inode_key(store, tx, inode_id, keyspace))
                    .unwrap_or_else(|| keyspace.inode(inode_id));
                let bytes = metadata.read(key)?.ok_or(
                    FileSystemError::CorruptState { reason: "superblock references a missing inode object" },
                )?;
                decode_inode(&bytes)?
            };
            if inode.inode_id != inode_id {
                return Err(FileSystemError::CorruptState {
                    reason: "inode object id does not match superblock",
                });
            }
            if inode.carries_child_namespace() {
                let dir_key = match manifest_directory_keys.as_ref() {
                    Some(keys) => *keys.get(&inode_id).ok_or(FileSystemError::CorruptState {
                        reason: "directory inode id is not present in the manifest",
                    })?,
                    None => match transaction_id {
                        Some(tx) => find_directory_key(metadata.raw_store()?, tx, inode_id, keyspace)
                            .unwrap_or_else(|| keyspace.directory(inode_id)),
                        None => keyspace.directory(inode_id),
                    },
                };
                let dir_bytes = metadata.read(dir_key)?.ok_or(
                    FileSystemError::CorruptState {
                        reason: "directory inode is missing its directory object",
                    },
                )?;
                let (directory, pages) = load_directory(
                    &inode, &dir_bytes, transaction_id.unwrap_or(inode.metadata_version), keyspace,
                    |key| directory_page_bytes(metadata, key),
                )?;
                if let Some(rows) = candidate_directory_rows.as_mut() {
                    rows.insert(
                        inode_id,
                        (TransactionManifestEntry {
                            role: TransactionManifestObjectRole::TransactionDirectory,
                            object_key: dir_key,
                            checksum: checksum64(&dir_bytes),
                        }, pages),
                    );
                }
                directories.insert(inode_id, directory);
            }
            inodes.insert(inode_id, inode);
        }
    }
    if manifest_inode_rows.is_some_and(|rows| !rows.is_empty()) {
        return Err(FileSystemError::CorruptState {
            reason: "transaction manifest contains an unallocated inode object",
        });
    }
    if let Some(store) = content_store {
        validate_loaded_state(store, &inodes, &directories)?;
    } else {
        validate_loaded_namespace_state(&inodes, &directories)?;
    }
    let crate::transaction_extent_map::LoadedMaps {
        maps: extent_maps, births: last_extent_map_write_tx, groups: selected_extent_groups,
    } = match manifest_entries {
        Some(entries) => manifest_extent_maps(
            metadata,
            entries,
            transaction_id.ok_or(FileSystemError::CorruptState {
                reason: "extent-map manifest has no transaction identity",
            })?,
            &inodes,
            keyspace,
        )?,
        None => crate::transaction_extent_map::LoadedMaps::default(),
    };
    // These maps are already selected. Hydrating the allocator does not
    // dirty them; replay records only the maps it actually changes.
    let dirty_extent_maps = BTreeSet::new();
    let mut snapshots = match manifest_entries {
        Some(entries) => manifest_snapshot_records(metadata, entries)?,
        None => BTreeMap::new(),
    };
    if manifest_entries.is_none() {
        if let Some(cg_id) = transaction_id {
            let store = metadata.raw_store()?;
            // Load current snapshot records from transaction manifest entries.
            let manifest_key = keyspace.transaction_manifest(cg_id);
            if let Some(manifest_bytes) = store.get(manifest_key)? {
                let manifest_bytes = read_transaction_manifest_payload(
                    keyspace,
                    cg_id,
                    manifest_bytes,
                    None,
                    |page| Ok(store.get(page)?),
                )?;
                let manifest = decode_transaction_manifest(&manifest_bytes)?;
                for entry in manifest.entries {
                    if entry.role == TransactionManifestObjectRole::TransactionExtentMap {
                        // Extent maps are now tracked within FileSystemState; skip here.
                        // They are loaded and validated separately during mount.
                    }
                    if entry.role == TransactionManifestObjectRole::TransactionSnapshotCatalogEntry
                    {
                        let snap_bytes =
                            store
                                .get(entry.object_key)?
                                .ok_or(FileSystemError::CorruptState {
                                    reason: "manifest references missing snapshot catalog entry",
                                })?;
                        let snapshot = decode_snapshot_record(&snap_bytes)?;
                        if snapshots.insert(snapshot.name.clone(), snapshot).is_some() {
                            return Err(FileSystemError::Decode {
                                object: "local filesystem superblock",
                                reason: "duplicate snapshot name",
                            });
                        }
                    }
                }
            }
        }
    }
    let state = FileSystemState {
        inode_authority: DatasetInodeAuthority::from_recovered_inode_ids(
            ROOT_DATASET_ID,
            superblock.next_inode_id,
            known_inode_ids.iter().copied(),
        ),
        generation: superblock.generation.max(1),
        inodes: Arc::new(inodes),
        directories: Arc::new(directories),
        snapshots,
        dirty_content: BTreeSet::new(),
        dirty_inodes: BTreeSet::new(),
        dirty_dirs: BTreeSet::new(),
        quota_table: QuotaTable::new(),
        space_accounting: SpaceAccounting::new(superblock.space_counters, SpaceDomainId::NONE),
        known_inode_ids,
        corrupted_inodes: BTreeSet::new(),
        committed_inode_keys: inode_keys,
        committed_directory_keys: manifest_directory_keys.unwrap_or_default(),
        change_streams: BTreeMap::new(),
        extent_maps: Arc::new(Mutex::new(extent_maps)),
        dirty_extent_maps,
        last_extent_map_write_tx,
        selected_extent_groups: Arc::new(selected_extent_groups),
        content_compression_policy: ContentCompressionPolicy::default(),
    };
    Ok(MaterializedFilesystem {
        state,
        candidate_directory_rows,
    })
}

fn validate_loaded_namespace_state(
    inodes: &BTreeMap<InodeId, InodeRecord>,
    directories: &BTreeMap<InodeId, DirectoryTable>,
) -> Result<()> {
    if !inodes.contains_key(&ROOT_INODE_ID) {
        return Err(FileSystemError::CorruptState {
            reason: "root inode is missing",
        });
    }
    if !directories.contains_key(&ROOT_INODE_ID) {
        return Err(FileSystemError::CorruptState {
            reason: "root directory object is missing",
        });
    }
    validate_namespace_invariants(inodes, directories)?;
    for (dir_id, directory) in directories {
        let dir_inode = inodes.get(dir_id).ok_or(FileSystemError::CorruptState {
            reason: "directory table has no matching inode",
        })?;
        if !dir_inode.is_directory() {
            return Err(FileSystemError::CorruptState {
                reason: "non-directory inode owns a directory table",
            });
        }
        for entry in directory.values() {
            let target = inodes
                .get(&entry.inode_id)
                .ok_or(FileSystemError::CorruptState {
                    reason: "directory entry references a missing inode",
                })?;
            if !namespace_entry_matches_target_inode(entry, target) {
                return Err(FileSystemError::CorruptState {
                    reason: "directory entry does not match target inode",
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_loaded_state(
    store: &LocalObjectStore,
    inodes: &BTreeMap<InodeId, InodeRecord>,
    directories: &BTreeMap<InodeId, DirectoryTable>,
) -> Result<()> {
    validate_loaded_namespace_state(inodes, directories)?;
    validate_loaded_file_content(store, inodes)
}

fn validate_loaded_file_content(
    store: &LocalObjectStore,
    inodes: &BTreeMap<InodeId, InodeRecord>,
) -> Result<()> {
    for inode in inodes.values() {
        if inode.is_file_like() {
            let _ = read_content_from_store(store, inode.inode_id, inode, None)?;
        }
    }
    Ok(())
}

pub(crate) fn mount_invariant_report_from_state(
    state: &FileSystemState,
) -> Result<MountInvariantReport> {
    validate_namespace_invariants(&state.inodes, &state.directories)
}

pub(crate) fn validate_namespace_invariants(
    inodes: &BTreeMap<InodeId, InodeRecord>,
    directories: &BTreeMap<InodeId, DirectoryTable>,
) -> Result<MountInvariantReport> {
    let root = inodes
        .get(&ROOT_INODE_ID)
        .ok_or(FileSystemError::CorruptState {
            reason: "mount invariant gate: root inode is missing",
        })?;
    if !root.carries_child_namespace() {
        return Err(FileSystemError::CorruptState {
            reason: "mount invariant gate: root inode is not a directory",
        });
    }
    if !directories.contains_key(&ROOT_INODE_ID) {
        return Err(FileSystemError::CorruptState {
            reason: "mount invariant gate: root directory table is missing",
        });
    }

    let mut directory_count = 0_u64;
    let mut file_like_count = 0_u64;
    let mut directory_entry_count = 0_u64;
    let mut hard_link_edge_count = 0_u64;
    let mut reference_counts: BTreeMap<InodeId, u64> = BTreeMap::new();
    let mut directory_parent_counts: BTreeMap<InodeId, u64> = BTreeMap::new();

    for inode in inodes.values() {
        reference_counts.entry(inode.inode_id).or_insert(0);
        if inode.carries_child_namespace() {
            directory_count = directory_count.saturating_add(1);
            directory_parent_counts.entry(inode.inode_id).or_insert(0);
            let directory =
                directories
                    .get(&inode.inode_id)
                    .ok_or(FileSystemError::CorruptState {
                        reason: "mount invariant gate: directory inode has no directory table",
                    })?;
            if inode.size != directory.len() as u64 {
                return Err(FileSystemError::CorruptState {
                    reason: "mount invariant gate: directory size does not match entry count",
                });
            }
        } else {
            if directories.contains_key(&inode.inode_id) {
                return Err(FileSystemError::CorruptState {
                    reason: "mount invariant gate: non-directory inode owns a directory table",
                });
            }
            if inode.is_file_like() {
                file_like_count = file_like_count.saturating_add(1);
            }
        }
    }

    for (parent_id, directory) in directories {
        let parent = inodes.get(parent_id).ok_or(FileSystemError::CorruptState {
            reason: "mount invariant gate: directory table has no parent inode",
        })?;
        if !parent.carries_child_namespace() {
            return Err(FileSystemError::CorruptState {
                reason: "mount invariant gate: directory table parent is not a directory",
            });
        }
        for entry in directory.values() {
            validate_name(&entry.name)?;
            let target = inodes
                .get(&entry.inode_id)
                .ok_or(FileSystemError::CorruptState {
                    reason: "mount invariant gate: directory entry references a missing inode",
                })?;
            if !namespace_entry_matches_target_inode(entry, target) {
                return Err(FileSystemError::CorruptState {
                    reason: "mount invariant gate: directory entry does not match target inode",
                });
            }
            directory_entry_count = directory_entry_count.saturating_add(1);
            let refs = reference_counts.entry(entry.inode_id).or_insert(0);
            *refs = (*refs).saturating_add(1);
            if entry.carries_child_namespace() {
                if entry.inode_id == ROOT_INODE_ID {
                    return Err(FileSystemError::CorruptState {
                        reason: "mount invariant gate: root inode appears as a child directory",
                    });
                }
                let parents = directory_parent_counts.entry(entry.inode_id).or_insert(0);
                *parents = (*parents).saturating_add(1);
                if *parents > 1 {
                    return Err(FileSystemError::CorruptState {
                        reason: "mount invariant gate: directory has more than one parent",
                    });
                }
            } else {
                hard_link_edge_count = hard_link_edge_count.saturating_add(1);
            }
        }
    }

    for (inode_id, inode) in inodes {
        let refs = reference_counts.get(inode_id).copied().unwrap_or(0);
        if inode.carries_child_namespace() {
            let parent_refs = directory_parent_counts.get(inode_id).copied().unwrap_or(0);
            let is_detached_directory = *inode_id != ROOT_INODE_ID && inode.nlink == 0;
            let directory = directories
                .get(inode_id)
                .ok_or(FileSystemError::CorruptState {
                    reason: "mount invariant gate: directory inode has no directory table",
                })?;
            if *inode_id == ROOT_INODE_ID {
                if parent_refs != 0 {
                    return Err(FileSystemError::CorruptState {
                        reason: "mount invariant gate: root directory has a parent entry",
                    });
                }
            } else if is_detached_directory {
                // An open directory description may retain an empty directory
                // after overwrite-rename detaches its last namespace entry.
                // It remains canonical orphan state until RELEASEDIR or
                // mount-time orphan recovery removes it.
                if parent_refs != 0 {
                    return Err(FileSystemError::CorruptState {
                        reason: "mount invariant gate: zero-link directory still has a parent",
                    });
                }
                if !directory.is_empty() {
                    return Err(FileSystemError::CorruptState {
                        reason: "mount invariant gate: zero-link directory is not empty",
                    });
                }
            } else if parent_refs != 1 {
                return Err(FileSystemError::CorruptState {
                    reason:
                        "mount invariant gate: non-root directory does not have exactly one parent",
                });
            }
            let child_directory_count = directory
                .values()
                .filter(|entry| entry.carries_child_namespace())
                .count() as u64;
            if !is_detached_directory {
                let expected_nlink = 2_u64.saturating_add(child_directory_count);
                if u64::from(inode.nlink) != expected_nlink {
                    return Err(FileSystemError::CorruptState { reason: "mount invariant gate: directory link count does not match child-directory topology" });
                }
            }
        } else {
            // A live handle may retain a canonical file-like inode after its
            // last directory entry is removed. Its committed nlink == 0 state
            // is the crash-recovery authority; mount-time orphan cleanup
            // removes it before accepting new handles.
            if refs == 0 && inode.nlink != 0 {
                return Err(FileSystemError::CorruptState {
                    reason: "mount invariant gate: linked non-directory inode is unreachable",
                });
            }
            if u64::from(inode.nlink) != refs {
                return Err(FileSystemError::CorruptState { reason: "mount invariant gate: file-like link count does not match directory references" });
            }
        }
    }

    let reachable = reachable_inodes_from_root(inodes, directories)?;
    // Zero-link file-like inodes and empty directories are intentionally
    // outside namespace reachability while an open handle keeps them live.
    let zero_link_orphans = inodes.values().filter(|inode| inode.nlink == 0).count();
    if reachable.len().saturating_add(zero_link_orphans) != inodes.len() {
        return Err(FileSystemError::CorruptState {
            reason: "mount invariant gate: committed root contains unreachable inode records",
        });
    }

    Ok(MountInvariantReport {
        design_rule: PRODUCTION_RECOVERY_DOCTRINE,
        invariant_gate_is_not_fsck: MOUNT_INVARIANT_GATE_IS_NOT_FSCK,
        inode_count: inodes.len() as u64,
        directory_count,
        file_like_count,
        directory_entry_count,
        hard_link_edge_count,
        reachable_inode_count: reachable.len() as u64,
        checked_link_counts: inodes.len() as u64,
        production_fsck_required: false,
    })
}

pub(crate) fn reachable_inodes_from_root(
    inodes: &BTreeMap<InodeId, InodeRecord>,
    directories: &BTreeMap<InodeId, DirectoryTable>,
) -> Result<BTreeSet<InodeId>> {
    let mut reachable = BTreeSet::new();
    let mut stack = vec![ROOT_INODE_ID];
    while let Some(inode_id) = stack.pop() {
        if !reachable.insert(inode_id) {
            continue;
        }
        let inode = inodes.get(&inode_id).ok_or(FileSystemError::CorruptState {
            reason: "mount invariant gate: reachability walk found a missing inode",
        })?;
        if inode.carries_child_namespace() {
            let directory = directories
                .get(&inode_id)
                .ok_or(FileSystemError::CorruptState {
                    reason: "mount invariant gate: reachability walk found a missing directory",
                })?;
            for entry in directory.values() {
                stack.push(entry.inode_id);
            }
        }
    }
    Ok(reachable)
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod bounded_rebake;

#[cfg(target_os = "linux")]
mod signed_graph;

#[cfg(target_os = "linux")]
pub(crate) mod ingest_coverage;

#[cfg(all(test, target_os = "linux"))]
mod signed_ingest_tests;

#[cfg(target_os = "linux")]
pub(crate) fn inspect_ingest_signed_graphs(pool: Pool, key: RootAuthenticationKey) -> Result<Option<()>> {
    PoolRuntime::inspect_ingest_graph(pool, |mut reads| {
        let (predecessor, successor) = reads.roots();
        for root in [predecessor, successor] {
            // Cached bytes have already paid for their reads. The retained
            // reader precharges every other framed pair.
            signed_graph::read_graph(root, key, &mut reads, |_, _, _| Ok(()), |reads, key, _| {
                Ok(reads.read(key)?)
            }, |_| Ok(()))?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod selection_authority_tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct ScriptedRecoverySource {
        store: LocalObjectStore,
        io_fail_transactions: BTreeSet<u64>,
        strict_content_io_fail_transactions: BTreeSet<u64>,
        operational_fail_transactions: BTreeSet<u64>,
        invalid_generations: BTreeSet<u64>,
        load_calls: Vec<u64>,
    }

    impl CommittedRootRecoverySource for ScriptedRecoverySource {
        fn raw_store(&self) -> &LocalObjectStore {
            &self.store
        }

        fn load_committed_state(
            &mut self,
            root: &RootCommitRecord,
            _supporting_store_indices: &BTreeSet<usize>,
            _root_authentication_key: RootAuthenticationKey,
        ) -> Result<FileSystemState> {
            self.load_calls.push(root.transaction_id);
            if self.invalid_generations.contains(&root.generation) {
                return Err(FileSystemError::CorruptState {
                    reason: "scripted invalid committed-root candidate",
                });
            }
            if self.io_fail_transactions.contains(&root.transaction_id) {
                return Err(FileSystemError::Store(StoreError::Io {
                    operation: "scripted candidate read",
                    path: self.store.root().join("scripted-candidate"),
                    source: std::io::Error::other("scripted candidate-local I/O failure"),
                }));
            }
            if self
                .strict_content_io_fail_transactions
                .contains(&root.transaction_id)
            {
                return Err(pool_candidate_content_error(FileSystemError::Store(
                    StoreError::InvalidOptions {
                        reason: "strict read could not inspect every placement receipt copy",
                    },
                )));
            }
            if self
                .operational_fail_transactions
                .contains(&root.transaction_id)
            {
                return Err(pool_candidate_content_error(FileSystemError::Store(
                    StoreError::InvalidOptions {
                        reason: "pool is locked: encryption key required for I/O",
                    },
                )));
            }
            Ok(initial_state())
        }

        fn read_current_content_for_retention(&self, key: ObjectKey) -> Result<Option<Vec<u8>>> {
            Ok(self.store.get(key)?)
        }

        fn load_online_verifier_state(
            &mut self,
            root: &RootCommitRecord,
            root_authentication_key: RootAuthenticationKey,
        ) -> Result<FileSystemState> {
            load_state_from_transaction(&mut self.store, root, root_authentication_key)
        }

        fn online_verifier_content_counts(&self, state: &FileSystemState) -> Result<(u64, u64)> {
            super::online_verifier_content_counts(&self.store, state)
        }
    }

    fn temp_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("tidefs-root-selection-{label}-{nonce}"))
    }

    fn scripted_source(label: &str) -> (PathBuf, ScriptedRecoverySource) {
        let root = temp_root(label);
        let _ = std::fs::remove_dir_all(&root);
        let store = LocalObjectStore::open(&root).expect("open scripted recovery store");
        (
            root,
            ScriptedRecoverySource {
                store,
                io_fail_transactions: BTreeSet::new(),
                strict_content_io_fail_transactions: BTreeSet::new(),
                operational_fail_transactions: BTreeSet::new(),
                invalid_generations: BTreeSet::new(),
                load_calls: Vec::new(),
            },
        )
    }

    fn root_for_transaction(transaction_id: u64, generation: u64) -> RootCommitRecord {
        RootCommitRecord {
            slot: root_slot_for_transaction(transaction_id),
            transaction_id,
            generation,
            next_inode_id: 2,
            inode_count: 1,
            superblock_checksum: IntegrityDigest64(1),
            manifest_checksum: IntegrityDigest64::ZERO,
            manifest_entry_count: 0,
            root_authentication: None,
        }
    }

    fn append_root_bytes(source: &mut ScriptedRecoverySource, slot: u64, bytes: &[u8]) {
        source
            .store
            .put(root_slot_object_key(slot), bytes)
            .expect("append root candidate");
        source.store.sync_all().expect("sync root candidate");
    }

    #[test]
    fn candidate_local_io_is_terminal_before_older_candidate() {
        let (root, mut source) = scripted_source("candidate-io-fallback");
        let older = root_for_transaction(2, 2);
        let newer = root_for_transaction(3, 3);
        append_root_bytes(&mut source, older.slot, &encode_root_commit(&older));
        append_root_bytes(&mut source, newer.slot, &encode_root_commit(&newer));
        source.io_fail_transactions.insert(newer.transaction_id);

        let error = match select_latest_committed_root_from_source(
            &mut source,
            RootAuthenticationKey::demo_key(),
        ) {
            Ok(_) => panic!("unresolved candidate I/O must prevent writable older-root fallback"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            FileSystemError::Store(StoreError::Io { .. })
        ));
        assert_eq!(source.load_calls, vec![newer.transaction_id]);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn strict_content_read_io_is_skippable_before_older_candidate() {
        let (root, mut source) = scripted_source("strict-content-io-fallback");
        let older = root_for_transaction(2, 2);
        let newer = root_for_transaction(3, 3);
        append_root_bytes(&mut source, older.slot, &encode_root_commit(&older));
        append_root_bytes(&mut source, newer.slot, &encode_root_commit(&newer));
        source
            .strict_content_io_fail_transactions
            .insert(newer.transaction_id);

        let selection = select_latest_committed_root_from_source(
            &mut source,
            RootAuthenticationKey::demo_key(),
        )
        .expect("object-local strict-read I/O must not fence an older candidate");
        assert_eq!(
            selection.report.selected_transaction_id,
            Some(older.transaction_id)
        );
        assert_eq!(selection.report.selected_generation, Some(older.generation));
        assert_eq!(
            source.load_calls,
            vec![newer.transaction_id, older.transaction_id]
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn operational_pool_failure_is_terminal_before_older_root_fallback() {
        let (root, mut source) = scripted_source("candidate-operational-failure");
        let older = root_for_transaction(2, 2);
        let newer = root_for_transaction(3, 3);
        append_root_bytes(&mut source, older.slot, &encode_root_commit(&older));
        append_root_bytes(&mut source, newer.slot, &encode_root_commit(&newer));
        source
            .operational_fail_transactions
            .insert(newer.transaction_id);

        assert!(matches!(
            select_latest_committed_root_from_source(
                &mut source,
                RootAuthenticationKey::demo_key()
            ),
            Err(FileSystemError::Store(StoreError::InvalidOptions {
                reason: "pool is locked: encryption key required for I/O"
            }))
        ));
        assert_eq!(source.load_calls, vec![newer.transaction_id]);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn divergent_quorum_roots_with_same_transaction_fail_closed() {
        let (root, mut source) = scripted_source("same-transaction-divergence");
        let first = root_for_transaction(2, 2);
        let mut second = first.clone();
        second.generation = 3;
        append_root_bytes(&mut source, first.slot, &encode_root_commit(&first));
        append_root_bytes(&mut source, second.slot, &encode_root_commit(&second));

        assert!(matches!(
            select_latest_committed_root_from_source(
                &mut source,
                RootAuthenticationKey::demo_key()
            ),
            Err(FileSystemError::CorruptState {
                reason: "conflicting authenticated committed roots share a transaction id"
            })
        ));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_same_transaction_candidate_does_not_veto_valid_authority() {
        let (root, mut source) = scripted_source("same-transaction-invalid-candidate");
        let valid = root_for_transaction(2, 2);
        let mut invalid = valid.clone();
        invalid.generation = 3;
        append_root_bytes(&mut source, valid.slot, &encode_root_commit(&valid));
        append_root_bytes(&mut source, invalid.slot, &encode_root_commit(&invalid));
        source.invalid_generations.insert(invalid.generation);

        let selection = select_latest_committed_root_from_source(
            &mut source,
            RootAuthenticationKey::demo_key(),
        )
        .expect("an invalid peer record must not veto valid same-transaction authority");
        assert_eq!(
            selection.report.selected_transaction_id,
            Some(valid.transaction_id)
        );
        assert_eq!(selection.report.selected_generation, Some(valid.generation));
        assert_eq!(source.load_calls, vec![valid.transaction_id; 2]);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn one_filesystem_root_version_and_current_transcript_are_required() {
        let key = RootAuthenticationKey::demo_key();
        let mut root = root_for_transaction(3, 3);
        root.root_authentication = Some(root_authentication_record_for_bytes(
            b"superblock",
            Some(b"manifest"),
        ));
        let coverage = RootAuthenticationDigest::from_bytes32([0x53; 32]);
        root.root_authentication.as_mut().unwrap().intent_coverage = coverage;
        let root = sign_root_commit(&root, key).unwrap();
        let bytes = encode_root_commit(&root);
        let version_range = ROOT_COMMIT_MAGIC.len()..ROOT_COMMIT_MAGIC.len() + 2;
        assert_eq!(
            &bytes[version_range.clone()],
            &FILESYSTEM_FORMAT_VERSION.to_le_bytes()
        );
        assert_eq!(
            decode_quorum_root_candidate(root.slot, &bytes).unwrap(),
            root
        );
        let summary_roundtrip = root_commit_from_summary(&root.summary());
        assert_eq!(encode_root_commit(&summary_roundtrip), bytes);
        assert_eq!(root.summary().intent_coverage, Some(coverage));
        validate_root_authentication_record(&summary_roundtrip, key).unwrap();
        let mut wrong_coverage = summary_roundtrip;
        wrong_coverage.root_authentication.as_mut().unwrap().intent_coverage =
            RootAuthenticationDigest::from_bytes32([0x54; 32]);
        assert!(validate_root_authentication_record(&wrong_coverage, key).is_err());
        for obsolete in [FILESYSTEM_FORMAT_VERSION + 1, FILESYSTEM_FORMAT_VERSION + 2] {
            let mut obsolete_bytes = bytes.clone();
            obsolete_bytes[version_range.clone()].copy_from_slice(&obsolete.to_le_bytes());
            assert!(
                matches!(decode_quorum_root_candidate(root.slot, &obsolete_bytes),
                Err(FileSystemError::FormatVersionIncompatible { filesystem_min, .. }) if filesystem_min == obsolete)
            );
        }
        let mut stale = root;
        stale
            .root_authentication
            .as_mut()
            .unwrap()
            .authentication_code = RootAuthenticationCode::ZERO;
        assert!(validate_root_authentication_record(&stale, key).is_err());
    }

    #[test]
    fn quorum_future_root_version_is_terminal_before_older_fallback() {
        let (root, mut source) = scripted_source("future-version-terminal");
        let older = root_for_transaction(2, 2);
        let future = root_for_transaction(3, 3);
        append_root_bytes(&mut source, older.slot, &encode_root_commit(&older));
        let mut future_bytes = encode_root_commit(&future);
        let future_version = FILESYSTEM_FORMAT_VERSION.checked_add(1).unwrap();
        future_bytes[ROOT_COMMIT_MAGIC.len()..ROOT_COMMIT_MAGIC.len() + 2]
            .copy_from_slice(&future_version.to_le_bytes());
        append_root_bytes(&mut source, future.slot, &future_bytes);

        assert!(matches!(
            select_latest_committed_root_from_source(
                &mut source,
                RootAuthenticationKey::demo_key()
            ),
            Err(FileSystemError::FormatVersionIncompatible {
                running_version: FILESYSTEM_FORMAT_VERSION,
                filesystem_min,
                filesystem_max,
            }) if filesystem_min == future_version && filesystem_max == future_version
        ));
        assert!(source.load_calls.is_empty());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn retired_lower_root_version_does_not_fence_newer_current_root() {
        let (root, mut source) = scripted_source("retired-version-skipped");
        let retired = root_for_transaction(2, 2);
        let current = root_for_transaction(3, 3);
        let mut retired_bytes = encode_root_commit(&retired);
        let retired_version = FILESYSTEM_FORMAT_VERSION.checked_sub(1).unwrap();
        retired_bytes[ROOT_COMMIT_MAGIC.len()..ROOT_COMMIT_MAGIC.len() + 2]
            .copy_from_slice(&retired_version.to_le_bytes());
        append_root_bytes(&mut source, retired.slot, &retired_bytes);
        append_root_bytes(&mut source, current.slot, &encode_root_commit(&current));

        let selection = select_latest_committed_root_from_source(
            &mut source,
            RootAuthenticationKey::demo_key(),
        )
        .expect("retired lower-version history should be skippable");
        assert_eq!(
            selection.report.selected_transaction_id,
            Some(current.transaction_id)
        );
        assert_eq!(source.load_calls, vec![current.transaction_id]);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn inadmissible_future_version_prefix_cannot_fence_current_root() {
        let (root, mut source) = scripted_source("future-prefix-inadmissible");
        let current = root_for_transaction(2, 2);
        append_root_bytes(&mut source, current.slot, &encode_root_commit(&current));
        let mut inadmissible = root_for_transaction(0, 3);
        inadmissible.slot = root_slot_for_transaction(0);
        let mut inadmissible_bytes = encode_root_commit(&inadmissible);
        let future_version = FILESYSTEM_FORMAT_VERSION.checked_add(1).unwrap();
        inadmissible_bytes[ROOT_COMMIT_MAGIC.len()..ROOT_COMMIT_MAGIC.len() + 2]
            .copy_from_slice(&future_version.to_le_bytes());
        append_root_bytes(&mut source, inadmissible.slot, &inadmissible_bytes);

        let selection = select_latest_committed_root_from_source(
            &mut source,
            RootAuthenticationKey::demo_key(),
        )
        .expect("inadmissible future prefix should be skipped");
        assert_eq!(
            selection.report.selected_transaction_id,
            Some(current.transaction_id)
        );
        assert_eq!(source.load_calls, vec![current.transaction_id]);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn root_candidate_stored_in_wrong_slot_is_never_loaded() {
        let (root, mut source) = scripted_source("wrong-slot");
        let candidate = root_for_transaction(2, 2);
        let wrong_slot = (candidate.slot + 1) % FILESYSTEM_ROOT_SLOT_COUNT;
        append_root_bytes(&mut source, wrong_slot, &encode_root_commit(&candidate));

        let selection = select_latest_committed_root_from_source(
            &mut source,
            RootAuthenticationKey::demo_key(),
        )
        .expect("wrong-slot candidate should be skipped");
        assert_eq!(
            selection.report.outcome,
            RecoveryProbeOutcome::ExplicitIntegrityOrMediaError
        );
        assert!(source.load_calls.is_empty());

        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod candidate_history_tests {
    use super::*;
    use crate::persistence::{persist_transaction_objects, publish_root_commit};
    use std::fs::OpenOptions;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_local_object_store::{
        segment_file_name, DeviceBacking, DeviceClass, DeviceConfig, DeviceKind, PoolConfig,
        PoolProperties, StoreOptions,
    };

    fn temp_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("tidefs-candidate-history-{label}-{nonce}"))
    }

    fn make_pool(label: &str) -> (PathBuf, Pool) {
        let root = temp_root(label);
        let data_root = root.join("pool");
        let replica_root = root.join("metadata-replica");
        // StoreOptions replicas are LocalObjectStore replicas. Use the
        // explicitly admitted single-store compatibility bridge so this
        // diagnostic fixture can exercise replicated candidate history; block
        // device admission is covered independently.
        let mut options = StoreOptions::test_fast();
        options.replica_paths = vec![replica_root];
        let config = PoolConfig {
            name: format!("candidate-history-{label}"),
            root_path: data_root.clone(),
            devices: vec![DeviceConfig {
                media_class: Default::default(),
                path: data_root.clone(),
                backing: DeviceBacking::DirectoryObjectStoreCompat,
                class: DeviceClass::Data,
                kind: DeviceKind::Single { path: data_root },
                encryption: None,
                compression: None,
            }],
        };
        let pool = Pool::create(config, PoolProperties::default(), &options)
            .expect("create candidate-history pool");
        (root, pool)
    }

    fn state_with_generation_uid_and_next_inode(
        generation: u64,
        uid: u32,
        next_inode_id: u64,
    ) -> FileSystemState {
        let mut state = initial_state();
        state.generation = generation;
        state.set_inode_authority_next_inode_id(next_inode_id);
        Arc::make_mut(&mut state.inodes)
            .get_mut(&ROOT_INODE_ID)
            .expect("root inode")
            .uid = uid;
        state
    }

    fn persist_candidate(
        pool: &mut Pool,
        state: &FileSystemState,
        key: RootAuthenticationKey,
    ) -> RootCommitRecord {
        let transaction_id = state.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID);
        let root = persist_transaction_objects(pool.raw_primary_store_mut(), state, transaction_id)
            .expect("persist candidate transaction objects");
        pool.raw_primary_store_mut()
            .sync_all()
            .expect("sync candidate transaction objects");
        publish_root_commit(pool.raw_primary_store_mut(), &root, key)
            .expect("publish candidate root");
        pool.raw_primary_store_mut()
            .sync_all()
            .expect("sync candidate root");
        root
    }

    #[test]
    fn authenticated_same_transaction_candidates_conflict_only_after_candidate_binding() {
        let (root, mut pool) = make_pool("authenticated-conflict");
        let key = RootAuthenticationKey::demo_key();
        let first = persist_candidate(
            &mut pool,
            &state_with_generation_uid_and_next_inode(2, 1001, 2),
            key,
        );
        let second = persist_candidate(
            &mut pool,
            &state_with_generation_uid_and_next_inode(2, 1002, 3),
            key,
        );
        assert_ne!(first.superblock_checksum, second.superblock_checksum);

        let error = match select_latest_committed_root_from_source(&mut pool, key) {
            Ok(_) => panic!("two independently valid same-transaction roots must conflict"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            FileSystemError::CorruptState {
                reason: "conflicting authenticated committed roots share a transaction id"
            }
        ));

        drop(pool);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn divergent_roots_with_one_transaction_id_do_not_form_quorum() {
        let root = temp_root("divergent-root-votes");
        let primary = root.join("primary");
        let replica = root.join("replica");
        let key = RootAuthenticationKey::demo_key();
        let slot_key = root_slot_object_key(root_slot_for_transaction(2));

        let persist_root = |path: &PathBuf, uid: u32, next_inode_id: u64| {
            let mut store = LocalObjectStore::open_with_options(path, StoreOptions::test_fast())
                .expect("open standalone store");
            crate::persistence::persist_state(
                &mut store,
                &state_with_generation_uid_and_next_inode(2, uid, next_inode_id),
                key,
            )
            .expect("persist standalone root");
            let report = recovery_probe_source(&mut store, key)
                .expect("standalone root must be recoverable");
            assert_eq!(report.outcome, RecoveryProbeOutcome::SelectedCommittedRoot);
            store
                .get(slot_key)
                .expect("read standalone root slot")
                .expect("standalone root slot must exist")
        };
        let primary_root_bytes = persist_root(&primary, 1001, 2);
        let replica_root_bytes = persist_root(&replica, 1002, 3);

        let primary_root = decode_root_commit(&primary_root_bytes).expect("decode primary root");
        let replica_root = decode_root_commit(&replica_root_bytes).expect("decode replica root");
        assert_eq!(primary_root.transaction_id, 2);
        assert_eq!(replica_root.transaction_id, 2);
        assert!(primary_root.root_authentication.is_some());
        assert!(replica_root.root_authentication.is_some());
        assert_ne!(primary_root_bytes, replica_root_bytes);

        let mut options = StoreOptions::test_fast();
        options.replica_paths = vec![replica];
        let mut store =
            LocalObjectStore::open_with_options(&primary, options).expect("reopen both stores");
        let selection = select_latest_committed_root(&mut store, key)
            .expect("divergent minority roots must produce a recovery report");

        assert_eq!(
            selection.report.outcome,
            RecoveryProbeOutcome::ExplicitIntegrityOrMediaError
        );
        assert_eq!(selection.report.selected_slot, None);
        assert_eq!(selection.report.selected_transaction_id, None);
        assert_eq!(selection.report.valid_committed_roots_seen, 0);
        assert!(selection.selected_root.is_none());
        assert!(selection.state.is_none());

        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pool_candidate_metadata_falls_back_to_matching_replica_history() {
        let (root, mut pool) = make_pool("metadata-replica-fallback");
        let key = RootAuthenticationKey::demo_key();
        let expected_uid = 4242;
        let committed = persist_candidate(
            &mut pool,
            &state_with_generation_uid_and_next_inode(2, expected_uid, 2),
            key,
        );
        let superblock_key = transaction_superblock_object_key(committed.transaction_id);
        let location = pool
            .raw_primary_store()
            .version_locations_across_stores(superblock_key)[0]
            .last()
            .copied()
            .expect("primary superblock location");
        let segment_path = pool
            .raw_primary_store()
            .segments_dir()
            .join(segment_file_name(location.segment_id));
        let mut segment = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&segment_path)
            .expect("open primary segment for corruption injection");
        segment
            .seek(SeekFrom::Start(location.payload_offset))
            .expect("seek primary superblock payload");
        let mut byte = [0_u8; 1];
        segment
            .read_exact(&mut byte)
            .expect("read primary superblock byte");
        byte[0] ^= 0xff;
        segment
            .seek(SeekFrom::Start(location.payload_offset))
            .expect("rewind primary superblock payload");
        segment
            .write_all(&byte)
            .expect("corrupt primary superblock payload");
        segment.sync_all().expect("sync primary corruption");
        drop(segment);

        let selection = select_latest_committed_root_from_source(&mut pool, key)
            .expect("matching replica metadata history should recover the candidate");
        assert_eq!(
            selection.report.selected_transaction_id,
            Some(committed.transaction_id)
        );
        assert_eq!(
            selection
                .state
                .expect("selected state")
                .inodes
                .get(&ROOT_INODE_ID)
                .expect("recovered root inode")
                .uid,
            expected_uid
        );

        drop(pool);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod mounted_pool_audit_retention_tests {
    use super::*;
    use crate::LocalFileSystem;
    use tidefs_local_object_store::{DeviceIoClass, PoolRedundancyPolicy, StoreOptions};

    #[test]
    fn pool_reopen_refuses_lost_current_content_without_selecting_retained_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let devices = [dir.path().join("member.img")];
        std::fs::File::create(&devices[0]).unwrap().set_len(16 << 20).unwrap();
        let metadata = dir.path().join("metadata");
        let key = RootAuthenticationKey::demo_key();
        let dataset_id = tidefs_pool_runtime::ROOT_DATASET_ID;
        let options = StoreOptions::test_fast();
        let open = |policy| {
            LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &metadata, &devices, "retention", PoolRedundancyPolicy::default(),
                options.clone(), key, policy,
            )
        };
        let old_payload = b"older Pool-authorized payload";
        let (snapshot, snapshot_id, old_content, selected, new_content) = {
            let mut fs = open(RecoveryPolicy::default()).expect("open filesystem");
            fs.create_file("/data", 0o644).unwrap();
            fs.replace_file("/data", old_payload).unwrap();
            fs.sync_all().unwrap();
            let inode = fs.stat("/data").unwrap();
            let old_content = content_object_key_for_version(inode.inode_id, inode.data_version);
            let summary = fs.create_snapshot("retain-older-root").unwrap();
            fs.replace_file("/data", b"newer payload without retained authority").unwrap();
            fs.sync_all().unwrap();
            let inode = fs.stat("/data").unwrap();
            let new_content = content_object_key_for_version(inode.inode_id, inode.data_version);
            assert_ne!(old_content, new_content);
            assert_eq!(fs.extract_snapshot_file_from_open_pool("retain-older-root", "/data").unwrap(), old_payload);
            let plan = fs.safe_root_retention_plan().expect("plan before content loss");
            assert!(plan.protected_committed_roots.contains(&summary.source_root));
            assert!(plan.protected_object_keys.contains(&old_content));
            let runtime = fs.pool_runtime();
            let snapshot_id = runtime.dataset_catalog().lookup("root@retain-older-root").unwrap();
            let snapshot = runtime.load_snapshot_root(snapshot_id).unwrap().source_reference;
            let selected = *runtime.dataset_root(dataset_id).unwrap();
            assert_ne!(snapshot, selected);
            (snapshot, snapshot_id, old_content, selected, new_content)
        };

        let before = {
            let mut pool = LocalFileSystem::block_device_pool_with_recovery_policy(
                &metadata, &devices, "retention", PoolRedundancyPolicy::default(),
                None, None, &options, RecoveryPolicy::default(),
            ).expect("open Pool to remove the current content receipt");
            assert!(pool.delete(DeviceIoClass::Data, new_content).unwrap());
            pool.sync_all().unwrap();
            std::fs::read(&devices[0]).unwrap()
        };
        for policy in [RecoveryPolicy::ReadOnly, RecoveryPolicy::default()] {
            let error = open(policy).expect_err("the selected filesystem requires its own content");
            assert!(matches!(error, FileSystemError::ReceiptAuthorityMissing { object_key, .. }
                if object_key == new_content), "{error:?}");
            assert!(std::fs::read(&devices[0]).unwrap() == before,
                "refused open must not write or reclaim member bytes");
        }

        let pool = LocalFileSystem::block_device_pool_with_recovery_policy(
            &metadata, &devices, "retention", PoolRedundancyPolicy::default(),
            None, None, &options, RecoveryPolicy::ReadOnly,
        ).expect("inspect the original Pool selection after refusal");
        let runtime = PoolRuntime::open(pool).unwrap();
        assert_eq!(runtime.dataset_root(dataset_id), Some(&selected));
        assert_eq!(runtime.load_snapshot_root(snapshot_id).unwrap().source_reference, snapshot);
        assert!(runtime.pool().get_with_current_receipt(DeviceIoClass::Data, old_content).unwrap().is_some());
    }
}

// ── cross-device committed-root quorum tests ─────────────────────

#[cfg(test)]
mod cross_device_quorum_tests {
    use super::*;
    use crate::object_keys::root_slot_object_key;
    use std::path::PathBuf;
    use tidefs_local_object_store::{LocalObjectStore, StoreOptions};

    fn make_store_opts(replica_paths: Vec<PathBuf>) -> StoreOptions {
        let mut opts = StoreOptions::test_fast();
        opts.replica_paths = replica_paths;
        opts
    }

    fn make_store(root: &PathBuf) -> LocalObjectStore {
        let _ = std::fs::remove_dir_all(root);
        LocalObjectStore::open(root).expect("open store")
    }

    fn write_root_slot_bytes(store: &mut LocalObjectStore, slot: u64, bytes: &[u8]) {
        let key = root_slot_object_key(slot);
        store.put(key, bytes).expect("put root slot bytes");
        store.sync_all().expect("sync");
    }

    fn cleanup_all(dirs: &[&PathBuf]) {
        for d in dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// Single store: quorum=1 always satisfied.
    #[test]
    fn single_store_quorum_satisfied() {
        let dir = PathBuf::from("/tmp/tidefs-workers/s3/test-single-quorum");
        let mut store = make_store(&dir);
        let slot = 0;
        write_root_slot_bytes(&mut store, slot, b"root-data");
        let key = root_slot_object_key(slot);
        let all_locs = store.version_locations_across_stores(key);
        assert_eq!(all_locs.len(), 1, "one store entry vector");
        assert!(!all_locs[0].is_empty(), "primary has history");
        assert_eq!(store.stores_count(), 1);
        cleanup_all(&[&dir]);
    }

    /// Two stores: across-stores aggregation.
    #[test]
    fn two_stores_version_locations_across_stores() {
        let primary = PathBuf::from("/tmp/tidefs-workers/s3/test-across-p");
        let rep = PathBuf::from("/tmp/tidefs-workers/s3/test-across-r");
        cleanup_all(&[&primary, &rep]);

        let opts = make_store_opts(vec![rep.clone()]);
        let mut store =
            LocalObjectStore::open_with_options(&primary, opts).expect("open with replica");
        assert_eq!(store.stores_count(), 2);

        let slot = 0;
        write_root_slot_bytes(&mut store, slot, b"root-data");

        let key = root_slot_object_key(slot);
        let all_locs = store.version_locations_across_stores(key);
        assert_eq!(all_locs.len(), 2, "primary + 1 replica");
        assert!(!all_locs[0].is_empty(), "primary history non-empty");
        assert!(
            !all_locs[1].is_empty(),
            "replica history non-empty after fan-out"
        );

        cleanup_all(&[&primary, &rep]);
    }

    /// stores_count reflects replica configuration.
    #[test]
    fn stores_count_with_replicas() {
        let primary = PathBuf::from("/tmp/tidefs-workers/s3/test-sc-p");
        let r1 = PathBuf::from("/tmp/tidefs-workers/s3/test-sc-r1");
        let r2 = PathBuf::from("/tmp/tidefs-workers/s3/test-sc-r2");
        cleanup_all(&[&primary, &r1, &r2]);

        let opts = make_store_opts(vec![r1.clone(), r2.clone()]);
        let store =
            LocalObjectStore::open_with_options(&primary, opts).expect("open with 2 replicas");
        assert_eq!(store.stores_count(), 3);

        cleanup_all(&[&primary, &r1, &r2]);
    }

    /// Minority copy: root only on primary, replica empty -> select_latest_committed_root
    /// must return ExplicitIntegrityOrMediaError (no root with quorum).
    #[test]
    fn minority_copy_on_one_of_two_stores_rejected() {
        let primary = PathBuf::from("/tmp/tidefs-workers/s3/test-minority-p");
        let rep = PathBuf::from("/tmp/tidefs-workers/s3/test-minority-r");
        cleanup_all(&[&primary, &rep]);

        // First, write a root into a primary-only store (no replica).
        {
            let mut primary_only = make_store(&primary);
            write_root_slot_bytes(&mut primary_only, 0, b"primary-only-root");
        }

        // Now open with replica configured (replica is empty = stale).
        let opts = make_store_opts(vec![rep.clone()]);
        let mut store =
            LocalObjectStore::open_with_options(&primary, opts).expect("open with stale replica");

        let selection = select_latest_committed_root(&mut store, RootAuthenticationKey::demo_key())
            .expect("select root");

        // Quorum=2 but only primary has a root.  The probe should not
        // find any valid root because the minority copy is rejected.
        assert_eq!(
            selection.report.outcome,
            RecoveryProbeOutcome::ExplicitIntegrityOrMediaError,
            "minority copy must be rejected"
        );

        cleanup_all(&[&primary, &rep]);
    }

    /// Majority copy: both stores have the root bytes.  Even though the
    /// test payload is not a valid RootCommitRecord (so state loading
    /// ultimately fails), both stores saw the same slot data, proving
    /// the fan-out and cross-store aggregation work together.
    #[test]
    fn majority_copy_on_two_stores_aggregates_both() {
        let primary = PathBuf::from("/tmp/tidefs-workers/s3/test-majority-p");
        let rep = PathBuf::from("/tmp/tidefs-workers/s3/test-majority-r");
        cleanup_all(&[&primary, &rep]);

        // Open with replica first; put data so both stores get it.
        {
            let opts = make_store_opts(vec![rep.clone()]);
            let mut store =
                LocalObjectStore::open_with_options(&primary, opts).expect("open with replica");
            write_root_slot_bytes(&mut store, 0, b"shared-root-data");
        }

        // Re-open: both stores have the root bytes.
        let opts = make_store_opts(vec![rep.clone()]);
        let store =
            LocalObjectStore::open_with_options(&primary, opts).expect("re-open with replica");

        // Verify that version_locations_across_stores sees both stores.
        let key = root_slot_object_key(0);
        let all_locs = store.version_locations_across_stores(key);
        assert_eq!(all_locs.len(), 2, "primary + 1 replica");
        assert!(!all_locs[0].is_empty(), "primary has root slot data");
        assert!(
            !all_locs[1].is_empty(),
            "replica has root slot data after fan-out"
        );

        cleanup_all(&[&primary, &rep]);
    }

    #[test]
    fn two_member_pool_recovers_exact_committed_filesystem_root() {
        let dir = tempfile::tempdir().expect("temporary mirror");
        let devices = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
        for (path, mib) in devices.iter().zip([16, 20]) {
            std::fs::File::create(path).unwrap().set_len(mib << 20).unwrap();
        }
        let root_key = RootAuthenticationKey::demo_key();
        let dataset_id = tidefs_pool_runtime::ROOT_DATASET_ID;
        let open = |policy| {
            crate::LocalFileSystem::open_with_block_devices_and_recovery_policy(
                dir.path().join("metadata"),
                &devices,
                "quorum",
                tidefs_local_object_store::PoolRedundancyPolicy::Replicated { copies: 2 },
                StoreOptions::test_fast(),
                root_key,
                policy,
            ).expect("open two-member Pool")
        };
        let file_path = "/quorum-test-file";
        let file_data = b"committed-root-quorum-live-write-payload";
        let (expected, root) = {
            let mut fs = open(RecoveryPolicy::default());
            assert!(fs.pool_runtime().pool().has_complete_raw_protection_mirror());
            let before = *fs.pool_runtime().dataset_root(dataset_id).unwrap();
            fs.create_file(file_path, 0o644).expect("create file");
            fs.write_file(file_path, 0, file_data).expect("write file");
            fs.sync_all().expect("persist both members");
            assert_eq!(fs.read_file(file_path).unwrap(), file_data);
            let runtime = fs.pool_runtime();
            let selected = *runtime.dataset_root(dataset_id).expect("committed typed root");
            assert_ne!(selected, before);
            let (_, root) = load_canonical_committed_state_for_dataset(runtime, dataset_id, root_key)
                .expect("authenticate selected live root");
            (selected, root.summary())
        };

        let mut fs = open(RecoveryPolicy::ReadOnly);
        let runtime = fs.pool_runtime();
        assert!(runtime.pool().is_read_only());
        assert!(runtime.pool().has_complete_raw_protection_mirror());
        runtime.pool().verify_live_canonical_receipt_selectors()
            .expect("verify persisted selectors on both raw members");
        assert_eq!(runtime.dataset_root(dataset_id), Some(&expected));
        assert_eq!(
            runtime.pool().read_verified_mirror_payload(expected.object_key, expected.digest)
                .expect("both member copies of the typed root are readable"),
            runtime.load_dataset_root(dataset_id, DatasetRootKind::Filesystem).unwrap(),
        );
        let verifier = fs.canonical_dataset_online_verifier_report()
            .expect("verify the reopened canonical root");
        assert!(verifier.passed(), "{verifier:?}");
        assert_eq!(verifier.selected_root, Some(root));
        assert_eq!(fs.read_file(file_path).expect("read after reopen"), file_data);
    }
}

#[cfg(test)]
mod receipt_validation_tests {
    use super::*;
    use crate::encoding::encode_content_chunk;
    use crate::types::PosixTimeRecord;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tidefs_local_object_store::pool::Pool;
    use tidefs_local_object_store::{
        DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass, DeviceKind, LocalObjectStore,
        PoolConfig, PoolProperties, StoreOptions,
    };
    use tidefs_types_vfs_core::S_IFREG;

    fn superblock_with_format_range(min: u16, max: u16) -> SuperblockRecord {
        SuperblockRecord {
            next_inode_id: 2,
            generation: 1,
            inode_count: 1,
            inode_allocation_bitmap: vec![1],
            space_counters: Default::default(),
            format_version_min: min,
            format_version_max: max,
        }
    }

    #[test]
    fn superblock_format_max_is_a_terminal_downgrade_fence() {
        let future = CURRENT_FORMAT_VERSION.checked_add(1).unwrap();
        let error = validate_superblock_format_compatibility(&superblock_with_format_range(
            CURRENT_FORMAT_VERSION,
            future,
        ))
        .expect_err("a newer last-writer version must fence this reader");
        assert!(matches!(
            error,
            FileSystemError::FormatVersionIncompatible {
                running_version: CURRENT_FORMAT_VERSION,
                filesystem_min: CURRENT_FORMAT_VERSION,
                filesystem_max,
            } if filesystem_max == future
        ));
    }

    #[test]
    fn superblock_format_range_must_be_nonzero_and_ordered() {
        for (min, max) in [
            (0, CURRENT_FORMAT_VERSION),
            (CURRENT_FORMAT_VERSION, 0),
            (2, 1),
        ] {
            assert!(matches!(
                validate_superblock_format_compatibility(&superblock_with_format_range(min, max)),
                Err(FileSystemError::CorruptState {
                    reason: "superblock contains an invalid format-version range"
                })
            ));
        }
        validate_superblock_format_compatibility(&superblock_with_format_range(
            CURRENT_FORMAT_VERSION,
            CURRENT_FORMAT_VERSION,
        ))
        .expect("the running writer version is compatible");
    }

    fn temp_dir(label: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("tidefs-recovery-receipt-test-{ts}-{label}"))
    }

    fn cleanup(dir: &PathBuf) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn make_store(root: &PathBuf) -> LocalObjectStore {
        let _ = std::fs::remove_dir_all(root);
        LocalObjectStore::open(root).expect("open store")
    }

    fn single_data_device_config(root: &PathBuf) -> PoolConfig {
        let data_dir = root.join("data");
        PoolConfig {
            name: "receipt-test-pool".into(),
            root_path: root.to_path_buf(),
            devices: vec![DeviceConfig {
                media_class: Default::default(),
                path: data_dir.clone(),
                backing: DeviceBacking::DirectoryObjectStoreCompat,
                class: DeviceClass::Data,
                kind: DeviceKind::Single { path: data_dir },
                encryption: None,
                compression: None,
            }],
        }
    }

    fn make_pool(root: &PathBuf) -> Pool {
        let _ = std::fs::remove_dir_all(root);
        let config = single_data_device_config(root);
        Pool::create(
            config,
            PoolProperties::default(),
            &StoreOptions::test_fast(),
        )
        .expect("create test pool")
    }

    fn make_file_inode(inode_id: u64, data_version: u64, size: u64) -> InodeRecord {
        InodeRecord {
            rdev: 0,
            inode_id: InodeId(inode_id),
            generation: Generation(1),
            facets: NodeKind::File.to_facets(),
            mode: S_IFREG | DEFAULT_FILE_PERMISSIONS,
            uid: 0,
            gid: 0,
            nlink: 1,
            size,
            data_version,
            metadata_version: 1,
            posix_time: PosixTimeRecord::now(),
            xattrs: BTreeMap::new(),
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        }
    }

    #[test]
    fn mounted_reclaim_evidence_requires_the_exact_dedup_payload() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut pool = Pool::create(
            PoolConfig {
                name: "reclaim-evidence".into(),
                root_path: dir.path().join("pool"),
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
        ).unwrap();
        let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
        let bytes = b"held snapshot content";
        let fingerprint = compute_content_fingerprint(bytes);
        let canonical = keyspace.content_dedup(&fingerprint);
        let refcount = keyspace.content_dedup_refcount(&fingerprint);
        let inode = make_file_inode(21, 1, bytes.len() as u64);
        let encode = |bytes| encode_content_chunk(&inode, 0, bytes, &ContentCompressionPolicy::off()).unwrap();
        let chunk = encode(bytes);
        let redirect = encode_dedup_redirect(canonical);
        let entry = TransactionManifestEntry {
            role: TransactionManifestObjectRole::VersionedContentChunk,
            object_key: keyspace.scope(content_chunk_object_key_for_version(inode.inode_id, inode.data_version, 0)),
            checksum: checksum64(&redirect),
        };
        pool.put(DeviceIoClass::Data, canonical, &chunk).unwrap();
        pool.put(DeviceIoClass::Data, entry.object_key, &redirect).unwrap();
        let mut evidence = ReclaimEntryEvidence::default();
        let mut root = RootCommitRecord {
            slot: 1,
            transaction_id: 1,
            generation: 1,
            next_inode_id: 22,
            inode_count: 2,
            superblock_checksum: IntegrityDigest64::ZERO,
            manifest_checksum: IntegrityDigest64::ZERO,
            manifest_entry_count: 0,
            root_authentication: None,
        };
        let dependencies = Some([canonical, refcount]);
        assert_eq!(evidence.observe(&pool, &entry, &root, keyspace, &mut 1).unwrap(), Some(dependencies));
        root.transaction_id += 1;
        assert_eq!(evidence.observe(&pool, &entry, &root, keyspace, &mut 0).unwrap(), Some(dependencies));

        // The redirect is still exact, but a durably receipted replacement at
        // its canonical key is not the fingerprint named by that redirect.
        pool.put(DeviceIoClass::Data, canonical, &encode(b"unrelated payload")).unwrap();
        assert_eq!(evidence.observe(&pool, &entry, &root, keyspace, &mut 0).unwrap(), None);
        assert!(matches!(
            evidence.observe(&pool, &entry, &root, keyspace, &mut 1),
            Err(FileSystemError::CorruptState { reason: "canonical retention dedup object identity mismatch" })
        ));
        pool.put(DeviceIoClass::Data, canonical, &chunk).unwrap();
        assert_eq!(evidence.observe(&pool, &entry, &root, keyspace, &mut 1).unwrap(), Some(dependencies));
    }

    #[test]
    fn cold_directory_materialization_checks_exact_signed_page_order() {
        let dir = tempfile::tempdir().unwrap();
        let key = RootAuthenticationKey::demo_key();
        let mut fs = crate::LocalFileSystem::open_with_root_authentication_key(
            dir.path(),
            StoreOptions::default(),
            key,
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs.set_auto_commit(false).unwrap();
        for ix in 0..96 {
            fs.create_file(format!("/wide-{ix:04}-0123456789abcdef"), 0o644).unwrap();
        }
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let dataset_id = keyspace.dataset_id();
        let (state, root) = load_canonical_committed_state(&fs.store, key).unwrap();
        assert_eq!(state.directories[&ROOT_INODE_ID].len(), 96);
        let (superblock, mut manifest, _) = read_pool_authenticated_transaction_manifest(
            fs.store.pool(), &root, key, keyspace,
        ).unwrap();
        let mut page_positions = manifest.entries.iter().enumerate().filter_map(|(ix, entry)| {
            (entry.role == TransactionManifestObjectRole::DirectoryPage).then_some(ix)
        });
        let left = page_positions.next().expect("first indexed directory page");
        let right = page_positions.next().expect("second indexed directory page");
        manifest.entries.swap(left, right);
        let bytes = encode_transaction_manifest(&manifest);
        let changed = sign_root_commit(&RootCommitRecord {
            manifest_checksum: checksum64(&bytes),
            root_authentication: Some(root_authentication_record_for_bytes(&superblock, Some(&bytes))),
            ..root
        }, key).unwrap();
        fs.store.pool_mut().put(DeviceIoClass::Metadata,
            keyspace.transaction_manifest(changed.transaction_id), &bytes).unwrap();
        fs.store.publish_dataset_root(dataset_id, DatasetRootKind::Filesystem,
            changed.transaction_id, &encode_root_commit(&changed)).unwrap();
        assert!(matches!(
            fs.recovery_audit(),
            Err(FileSystemError::CorruptState {
                reason: "transaction manifest does not exactly match the loaded committed root"
            })
        ));
        drop(fs);

        let member = crate::LocalFileSystem::default_development_device_path(dir.path());
        let before = blake3::hash(&std::fs::read(&member).unwrap());
        let report = crate::LocalFileSystem::probe_recovery_with_root_authentication_key(
            dir.path(),
            StoreOptions::default(),
            key,
        )
        .unwrap();
        assert_eq!(report.outcome, RecoveryProbeOutcome::ExplicitIntegrityOrMediaError);
        assert_eq!(report.root_slot_candidates_seen, 1);
        assert_eq!(report.selected_generation, None);
        assert_eq!(report.valid_committed_roots_seen, 0);
        let audit = crate::audit_recovery_with_root_authentication_key(
            dir.path(),
            StoreOptions::default(),
            key,
        )
        .unwrap();
        assert_eq!(audit.outcome, RecoveryAuditOutcome::ExplicitIntegrityOrMediaError);
        assert_eq!(audit.invalid_root_candidates, 1);
        assert!(audit.selected_root.is_none());
        assert!(audit.valid_committed_roots.is_empty());
        assert_eq!(blake3::hash(&std::fs::read(&member).unwrap()), before);
        assert!(crate::LocalFileSystem::open_with_root_authentication_key(
            dir.path(),
            StoreOptions::default(),
            key,
        )
        .is_err());
    }

    #[test]
    fn cold_metadata_windows_refuse_the_first_invalid_manifest_row() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let auth = RootAuthenticationKey::demo_key();
        let mut fs = crate::LocalFileSystem::open_with_block_devices(
            dir.path(), &[member], StoreOptions::default(), auth,
        ).unwrap();
        fs.stop_background_scheduler();
        fs.set_auto_commit(false).unwrap();
        for i in 0..(2 * TRANSACTION_METADATA_READ_WINDOW) {
            fs.create_dir(format!("/dir-{i:04}"), 0o750).unwrap();
        }
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let root = root_commit_from_summary(&fs.selected_committed_root_summary().unwrap());
        let pool = fs.store.pool();
        let (_, manifest, _) = read_pool_authenticated_transaction_manifest(
            pool, &root, auth, keyspace,
        ).unwrap();
        assert!(manifest.entries.len() > 2 * TRANSACTION_METADATA_READ_WINDOW);
        let mut inodes = manifest.entries.iter().filter(|entry| {
            entry.role == TransactionManifestObjectRole::TransactionInode
        });
        let first = inodes.next().unwrap();
        let second = inodes.next().unwrap();
        let good = pool.get_requiring_placement_receipt(DeviceIoClass::Metadata, first.object_key)
            .unwrap().unwrap();
        assert_eq!(pool.singleton_metadata_read_probe().unwrap()(first.object_key).as_deref(), Some(good.as_slice()));
        assert_eq!(load_canonical_committed_state(&fs.store, auth).unwrap().0.inodes.len(),
            2 * TRANSACTION_METADATA_READ_WINDOW + 1);
        let mut candidate = read_pool_transaction_candidate_objects(pool, &root, auth, keyspace).unwrap();
        let superblock = decode_candidate_superblock(&root, &candidate.superblock_bytes).unwrap();
        let omitted = candidate.objects.remove(&first.object_key).unwrap();
        assert_eq!(omitted, good);
        assert!(matches!(
            load_state_from_superblock_for_content_inspection(
                MetadataSource::Candidate(&candidate.objects),
                &superblock,
                root.transaction_id,
                &candidate.manifest.entries,
                keyspace,
            ),
            Err(FileSystemError::CorruptState {
                reason: "transaction manifest references a missing namespace object",
            })
        ));
        assert_eq!(pool.get_requiring_placement_receipt(DeviceIoClass::Metadata, first.object_key)
            .unwrap(), Some(omitted));
        let pool = fs.store.pool_mut();
        pool.put(DeviceIoClass::Metadata, first.object_key, b"other receipted bytes").unwrap();
        pool.raw_primary_store_mut().retire_raw_objects([second.object_key]).unwrap();
        let pool = fs.store.pool();
        assert!(pool.singleton_metadata_read_probe().unwrap()(second.object_key).is_none());
        let workers = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        let probe = pool.singleton_metadata_read_probe().unwrap();
        let checked = |entry: &TransactionManifestEntry| {
            validate_pool_transaction_metadata_entry_with(entry, &root, keyspace, |key, reason| {
                probe(key).ok_or(FileSystemError::CorruptState { reason })
            })
        };
        let owner = |entry: &TransactionManifestEntry| {
            validate_pool_transaction_metadata_entry(pool, entry, &root, keyspace)
        };
        let result = read_transaction_metadata_windows(&workers, &manifest.entries, checked, owner, |_, _| {});
        assert!(matches!(result, Err(FileSystemError::CorruptState {
            reason: "canonical manifest metadata object checksum mismatch",
        })));
        assert!(matches!(load_canonical_committed_state(&fs.store, auth), Err(FileSystemError::CorruptState {
            reason: "canonical manifest metadata object checksum mismatch",
        })));
    }

    #[test]
    fn sealed_publication_seeds_only_exact_current_reclaim_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut fs = crate::LocalFileSystem::open_with_block_devices(
            dir.path(), &[member], StoreOptions::default(), RootAuthenticationKey::demo_key(),
        ).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_file("/file", 0o644).unwrap();
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let root = root_commit_from_summary(&fs.selected_committed_root_summary().unwrap());
        let (_, manifest, _) = read_pool_authenticated_transaction_manifest(
            fs.store.pool(), &root, RootAuthenticationKey::demo_key(), keyspace,
        ).unwrap();
        let entry = manifest.entries.iter().find(|entry| {
            entry.role == TransactionManifestObjectRole::TransactionInode
                && fs.filesystem.idle_reclaim_evidence.entries.contains_key(&entry.object_key)
        }).expect("publication provides exact reclaim evidence without a prior walk").clone();
        let evidence = &mut fs.filesystem.idle_reclaim_evidence;
        assert_eq!(evidence.observe(fs.store.pool(), &entry, &root, keyspace, &mut 0).unwrap(), Some(None));
        let valid = fs.store.pool().get_requiring_placement_receipt(DeviceIoClass::Metadata, entry.object_key)
            .unwrap().unwrap();
        fs.store.pool_mut().put(DeviceIoClass::Metadata, entry.object_key, b"different sealed metadata").unwrap();
        assert!(matches!(
            evidence.observe(fs.store.pool(), &entry, &root, keyspace, &mut 1),
            Err(FileSystemError::CorruptState { reason: "canonical manifest metadata object checksum mismatch" })
        ));
        fs.store.pool_mut().put(DeviceIoClass::Metadata, entry.object_key, &valid).unwrap();
        assert_eq!(evidence.observe(fs.store.pool(), &entry, &root, keyspace, &mut 1).unwrap(), Some(None));
        assert_eq!(evidence.observe(fs.store.pool(), &entry, &root, keyspace, &mut 0).unwrap(), Some(None));
    }

    #[test]
    fn paged_extent_maps_reassemble_exactly_and_reject_mixed_roots() {
        use crate::transaction_extent_map::{encode_storage, object_key};
        use tidefs_extent_map::ExtentMap;
        let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
        let mut inodes = (*initial_state().inodes).clone();
        let inode = InodeId(7);
        inodes.insert(inode, make_file_inode(7, 1, 0));
        let mut map = ExtentMap::new();
        for i in 0..400 { map.allocate(i * 8192, 4096).unwrap(); }
        let old = encode_storage(inode, 4, &map).unwrap();
        map.allocate(400 * 8192, 4096).unwrap();
        let next = encode_storage(inode, 5, &map).unwrap();
        assert!(old.pages.len() > 3 && next.pages.iter().any(|p| old.pages.contains(p)));
        let reopen = |rows: Vec<&Vec<u8>>| {
            let entries = rows.iter().map(|b| TransactionManifestEntry {
                role: TransactionManifestObjectRole::TransactionExtentMap,
                object_key: object_key(keyspace,b), checksum: checksum64(b),
            }).collect::<Vec<_>>();
            let objects = entries.iter().zip(rows).map(|(e,b)| (e.object_key,b.clone())).collect();
            manifest_extent_maps(MetadataSource::Candidate(&objects), &entries, 5, &inodes, keyspace)
        };
        let rows = |p: &crate::transaction_extent_map::EncodedMap| -> Vec<Vec<u8>> {
            p.pages.iter().chain([&p.root]).cloned().collect()
        };
        let old_rows = rows(&old);
        let next_rows = rows(&next);
        let loaded = reopen(next_rows.iter().rev().collect()).unwrap();
        assert_eq!(loaded.births[&inode], 5);
        let mut expected = Vec::new(); map.serialize(&mut expected).unwrap();
        let mut actual = Vec::new(); loaded.maps[&inode].serialize(&mut actual).unwrap();
        assert_eq!(expected, actual);
        assert_eq!(reopen(old_rows.iter().collect()).unwrap().births[&inode], 4);
        assert!(reopen(next_rows.iter().skip(1).collect()).is_err());
        assert!(reopen(next.pages.iter().chain([&old.root]).collect()).is_err());
        assert!(reopen(next_rows.iter().chain([&next.pages[0]]).collect()).is_err());
    }

    #[test]
    fn selected_small_extent_map_group_and_standalone_are_disjoint() {
        use crate::transaction_extent_map::{encode, encode_group, object_key};
        let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
        let mut inodes = (*initial_state().inodes).clone();
        let map = tidefs_extent_map::ExtentMap::new();
        let first = encode(InodeId(7), 3, &map).unwrap();
        let peer = encode(InodeId(8), 4, &map).unwrap();
        let third = encode(InodeId(9), 5, &map).unwrap();
        for id in 7..=9 {
            inodes.insert(InodeId(id), make_file_inode(id, 1, 0));
        }
        let group = encode_group(&[&first, &peer]).unwrap();
        let row = |bytes: &[u8]| TransactionManifestEntry {
            role: TransactionManifestObjectRole::TransactionExtentMap,
            object_key: object_key(keyspace, bytes),
            checksum: checksum64(bytes),
        };
        let open = |pairs: &[(TransactionManifestEntry, Vec<u8>)], tx| {
            let entries: Vec<_> = pairs.iter().map(|(entry, _)| entry.clone()).collect();
            let objects = pairs.iter().map(|(entry, bytes)| (entry.object_key, bytes.clone())).collect();
            manifest_extent_maps(MetadataSource::Candidate(&objects), &entries, tx, &inodes, keyspace)
        };
        let peers = vec![(row(&group), group.clone()), (row(&third), third)];
        assert_eq!(open(&peers, 6).unwrap().births,
            BTreeMap::from([(InodeId(7), 3), (InodeId(8), 4), (InodeId(9), 5)]));
        assert!(open(&peers, 3).is_err());
        let mut duplicate = peers.clone();
        duplicate.push((row(&first), first));
        assert!(open(&duplicate, 6).is_err());
        let mut damaged = peers;
        damaged[0].1.pop();
        assert!(open(&damaged, 6).is_err());
    }

    #[test]
    fn immutable_extent_map_owner_birth_and_payload_are_bound() {
        use crate::transaction_extent_map::{encode, object_key};

        let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
        let tx = 52;
        let mut inodes = (*initial_state().inodes).clone();
        let file = InodeId(7);
        inodes.insert(file, make_file_inode(file.get(), 1, 0));
        let map = tidefs_extent_map::ExtentMap::new();
        let entry = |bytes: &[u8]| TransactionManifestEntry {
            role: TransactionManifestObjectRole::TransactionExtentMap,
            object_key: object_key(keyspace, bytes),
            checksum: checksum64(bytes),
        };
        let decode = |rows: &[(TransactionManifestEntry, Vec<u8>)]| {
            let entries: Vec<_> = rows.iter().map(|(entry, _)| entry.clone()).collect();
            let objects = rows
                .iter()
                .map(|(entry, bytes)| (entry.object_key, bytes.clone()))
                .collect();
            manifest_extent_maps(MetadataSource::Candidate(&objects), &entries, tx, &inodes, keyspace)
        };
        let exact = encode(file, tx - 3, &map).unwrap();
        assert_eq!(
            decode(&[(entry(&exact), exact.clone())]).unwrap().births,
            BTreeMap::from([(file, tx - 3)])
        );
        for (owner, birth) in [
            (file, tx + 1),
            (file, 0),
            (ROOT_INODE_ID, tx),
            (InodeId(88), tx),
        ] {
            let invalid = encode(owner, birth, &map).unwrap();
            assert!(decode(&[(entry(&invalid), invalid)]).is_err());
        }
        let different_birth = encode(file, tx - 1, &map).unwrap();
        assert!(
            decode(&[
                (entry(&exact), exact.clone()),
                (entry(&different_birth), different_birth)
            ])
            .is_err()
        );
        let mut wrong_key = entry(&exact);
        wrong_key.object_key = ObjectKey::from_name("wrong extent-map key");
        assert!(decode(&[(wrong_key, exact.clone())]).is_err());
        let mut unbound = Vec::new();
        map.serialize(&mut unbound).unwrap();
        assert!(decode(&[(entry(&unbound), unbound)]).is_err());
        let mut wrong_checksum = entry(&exact);
        wrong_checksum.checksum = IntegrityDigest64::ZERO;
        assert!(decode(&[(wrong_checksum, exact.clone())]).is_err());
        let mut trailing = exact;
        trailing.push(0);
        assert!(decode(&[(entry(&trailing), trailing)]).is_err());
    }

    fn make_chunk_ref(
        inode: &InodeRecord,
        chunk_index: u64,
        len: u32,
        placement_receipt_generation: u64,
    ) -> ContentChunkRef {
        let payload = chunk_payload(chunk_index, len);
        let encoded = encode_content_chunk(inode, chunk_index, &payload, &Default::default())
            .expect("encode recovery fixture chunk reference");
        ContentChunkRef {
            chunk_index,
            data_version: inode.data_version,
            len,
            checksum: checksum64(&encoded),
            placement_receipt_generation,
        }
    }

    fn chunk_payload(chunk_index: u64, len: u32) -> Vec<u8> {
        vec![0x40_u8.wrapping_add(chunk_index.to_le_bytes()[0]); len as usize]
    }

    fn encoded_chunk(inode: &InodeRecord, chunk_ref: &ContentChunkRef) -> Vec<u8> {
        encode_content_chunk(
            inode,
            chunk_ref.chunk_index,
            &chunk_payload(chunk_ref.chunk_index, chunk_ref.len),
            &Default::default(),
        )
        .expect("encode recovery fixture chunk")
    }

    fn put_chunk_data(
        store: &mut LocalObjectStore,
        inode: &InodeRecord,
        chunk_ref: &ContentChunkRef,
    ) {
        let key = content_chunk_object_key_for_version(
            inode.inode_id,
            chunk_ref.data_version,
            chunk_ref.chunk_index,
        );
        let encoded = encoded_chunk(inode, chunk_ref);
        store.put(key, &encoded).expect("put chunk data");
        store.sync_all().expect("sync");
    }

    /// A chunk with zero placement_receipt_generation should have
    /// missing_receipt = true but receipt_mismatch = false (no pool
    /// validation is triggered).
    #[test]
    fn chunk_with_zero_receipt_generation_marks_missing_receipt() {
        let root = temp_dir("zero-receipt-gen");
        let mut store = make_store(&root);
        let inode = make_file_inode(2, 1, 4096);
        let chunk_ref = make_chunk_ref(&inode, 0, 4096, 0);
        put_chunk_data(&mut store, &inode, &chunk_ref);
        let mut report = FilesystemContentInspectionReport::empty();

        inspect_chunk_object(&store, &inode, &chunk_ref, &mut report, None)
            .expect("inspect_chunk_object success");

        assert_eq!(report.referenced_objects.len(), 1);
        let obj = &report.referenced_objects[0];
        assert!(
            obj.missing_receipt,
            "chunk with zero receipt generation must have missing_receipt=true"
        );
        assert!(
            !obj.receipt_mismatch,
            "chunk with zero receipt generation must not have receipt_mismatch=true"
        );
        assert_eq!(report.receipt_mismatches, 0);
        cleanup(&root);
    }

    /// A non-hole chunk with non-zero receipt generation and a matching
    /// pool receipt should not be flagged.
    #[test]
    fn chunk_with_matching_pool_receipt_not_flagged() {
        let store_root = temp_dir("matching-receipt-store");
        let pool_root = temp_dir("matching-receipt-pool");
        let mut store = make_store(&store_root);
        let mut pool = make_pool(&pool_root);
        let inode = make_file_inode(2, 1, 4096);

        let chunk_key = content_chunk_object_key_for_version(inode.inode_id, 1, 0);
        let mut chunk_ref = make_chunk_ref(&inode, 0, 4096, 0);
        // Use put_with_receipt to get the pool-assigned generation, then
        // build a chunk_ref that carries that exact generation.
        let (_stored, receipt) = pool
            .put_with_receipt(
                DeviceIoClass::Data,
                chunk_key,
                &encoded_chunk(&inode, &chunk_ref),
            )
            .expect("put_with_receipt in pool");
        let receipt_generation = receipt.generation;
        chunk_ref.placement_receipt_generation = receipt_generation;

        // Verify the pool can find its own receipt before inspection.
        let pool_receipt = pool
            .placement_receipt_for_key(DeviceIoClass::Data, chunk_key)
            .expect("placement_receipt_for_key ok")
            .expect("pool must find its own receipt");
        assert_eq!(
            pool_receipt.generation,
            receipt_generation,
            "pool receipt gen {pool_gen} must match put_with_receipt return {receipt_generation}",
            pool_gen = pool_receipt.generation
        );

        put_chunk_data(&mut store, &inode, &chunk_ref);

        let mut report = FilesystemContentInspectionReport::empty();
        inspect_chunk_object(&store, &inode, &chunk_ref, &mut report, Some(&pool))
            .expect("inspect_chunk_object success");

        assert_eq!(report.referenced_objects.len(), 1);
        let obj = &report.referenced_objects[0];
        assert!(
            !obj.receipt_mismatch,
            "matching receipt must not be flagged"
        );
        assert_eq!(report.receipt_mismatches, 0);
        cleanup(&store_root);
        cleanup(&pool_root);
    }

    /// A chunk with a non-zero receipt generation where the pool has no
    /// receipt for the key should be flagged as a receipt mismatch.
    #[test]
    fn chunk_with_missing_pool_receipt_flagged() {
        let store_root = temp_dir("missing-pool-receipt-store");
        let pool_root = temp_dir("missing-pool-receipt-pool");
        let mut store = make_store(&store_root);
        let pool = make_pool(&pool_root);
        let inode = make_file_inode(2, 1, 4096);
        let chunk_ref = make_chunk_ref(&inode, 0, 4096, 5);
        put_chunk_data(&mut store, &inode, &chunk_ref);

        let mut report = FilesystemContentInspectionReport::empty();
        inspect_chunk_object(&store, &inode, &chunk_ref, &mut report, Some(&pool))
            .expect("inspect_chunk_object success");

        assert_eq!(report.referenced_objects.len(), 1);
        let obj = &report.referenced_objects[0];
        assert!(
            obj.receipt_mismatch,
            "missing pool receipt must be flagged as mismatch"
        );
        assert_eq!(report.receipt_mismatches, 1);
        cleanup(&store_root);
        cleanup(&pool_root);
    }

    /// A chunk with no pool provided should never trigger receipt validation
    /// and should therefore never set receipt_mismatch.
    #[test]
    fn chunk_without_pool_never_flags_mismatch() {
        let root = temp_dir("no-pool-mismatch");
        let mut store = make_store(&root);
        let inode = make_file_inode(2, 1, 4096);
        let chunk_ref = make_chunk_ref(&inode, 0, 4096, 5);
        put_chunk_data(&mut store, &inode, &chunk_ref);
        let mut report = FilesystemContentInspectionReport::empty();

        inspect_chunk_object(&store, &inode, &chunk_ref, &mut report, None)
            .expect("inspect_chunk_object success");

        assert_eq!(report.referenced_objects.len(), 1);
        let obj = &report.referenced_objects[0];
        assert!(
            !obj.receipt_mismatch,
            "without pool no mismatch can be detected"
        );
        assert_eq!(report.receipt_mismatches, 0);
        cleanup(&root);
    }

    /// Receipt validation state accumulates across multiple chunk inspections
    /// with both matching and mismatching receipts.
    #[test]
    fn receipt_mismatch_counter_accumulates_across_chunks() {
        let store_root = temp_dir("accum-mismatch-store");
        let pool_root = temp_dir("accum-mismatch-pool");
        let mut store = make_store(&store_root);
        let mut pool = make_pool(&pool_root);
        let inode = make_file_inode(2, 1, 3 * 4096);

        // Chunk 0: match pool receipt generation -> no mismatch
        let key0 = content_chunk_object_key_for_version(inode.inode_id, 1, 0);
        let mut chunk0 = make_chunk_ref(&inode, 0, 4096, 0);
        let (_s0, r0) = pool
            .put_with_receipt(DeviceIoClass::Data, key0, &encoded_chunk(&inode, &chunk0))
            .expect("put chunk0");
        chunk0.placement_receipt_generation = r0.generation;
        put_chunk_data(&mut store, &inode, &chunk0);

        // Chunk 1: receipt gen 7, pool has NO receipt for this key -> mismatch
        let chunk1 = make_chunk_ref(&inode, 1, 4096, 7);
        put_chunk_data(&mut store, &inode, &chunk1);

        // Chunk 2: receipt gen mismatches pool gen -> mismatch
        let key2 = content_chunk_object_key_for_version(inode.inode_id, 1, 2);
        let mut chunk2 = make_chunk_ref(&inode, 2, 4096, 0);
        let (_s2, r2) = pool
            .put_with_receipt(DeviceIoClass::Data, key2, &encoded_chunk(&inode, &chunk2))
            .expect("put chunk2");
        // Deliberately use a generation that differs from the pool receipt.
        let mismatched_gen = r2.generation.saturating_add(1);
        chunk2.placement_receipt_generation = mismatched_gen;
        put_chunk_data(&mut store, &inode, &chunk2);

        let mut report = FilesystemContentInspectionReport::empty();
        inspect_chunk_object(&store, &inode, &chunk0, &mut report, Some(&pool)).expect("chunk0 ok");
        inspect_chunk_object(&store, &inode, &chunk1, &mut report, Some(&pool)).expect("chunk1 ok");
        inspect_chunk_object(&store, &inode, &chunk2, &mut report, Some(&pool)).expect("chunk2 ok");

        assert_eq!(report.referenced_objects.len(), 3);
        assert!(
            !report.referenced_objects[0].receipt_mismatch,
            "chunk0 matched"
        );
        assert!(
            report.referenced_objects[1].receipt_mismatch,
            "chunk1 missing pool receipt"
        );
        assert!(
            report.referenced_objects[2].receipt_mismatch,
            "chunk2 gen mismatch"
        );
        assert_eq!(report.receipt_mismatches, 2);
        cleanup(&store_root);
        cleanup(&pool_root);
    }
}
