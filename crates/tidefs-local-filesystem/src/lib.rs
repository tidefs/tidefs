// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]
#![deny(dead_code)]
#![deny(unused_imports)]

//! Local filesystem model over the TideFS Local Object Store.
//!
//! # Kernel-portability boundary
//!
//! This crate is on the path to kernel residency.  Two layers are separated
//! by a source-level boundary tracked by [`build.rs`]:
//!
//! **Kernel-portable product-core types** (carried into Rust-for-Linux):
//! - `LockType`, `LockRange`, `LockConflict`, `LockList`, `LockTracker`
//!   owned by [`tidefs_types_vfs_core`].
//! - Policy-observation builds additionally use `StorageAuthorityToken` from
//!   `tidefs_types_claim_ledger_core` in obligation/budget/claim records.
//! - `InodeId`, `Errno`, `NodeKind`, `NodeFacets`, `LockSpec`, `StatFs`,
//!   and other VFS boundary scalars from [`tidefs_types_vfs_core`].
//!
//! **Userspace-only harness layer** (not portable into the kernel):
//! - `std::fs`, `std::path::Path`, `std::thread`, `std::time::Duration`
//!   and `Instant` — host I/O and threading primitives.
//! - [`tidefs_background_scheduler`] — userspace background-service worker.
//! - [`tidefs_quorum_write_runtime`] — userspace multi-replica write runtime.
//!
//! The kernel-portability check in [`build.rs`] fails the build when a
//! forbidden direct dependency (POSIX adapter worker crates,
//! control-plane scaffold crates) reappears.  Full-kernel validation
//! gates must not close against this crate until the userspace-only
//! layer is extracted behind a `cfg(feature = "userspace")` guard.
//!
//! # Overview
//!
//! The first filesystem-shaped storage slice in TideFS. It publishes
//! namespace changes through immutable transaction objects and root-slot
//! commits on top of [`tidefs_local_object_store`]. On reopen, it selects the
//! newest authenticated root whose content remains readable through current
//! Pool placement receipts.
//!
//! Writes are grouped by `CommitGroupManager`. A group proceeds through
//! `Open → Quiesce → Sync`; the synced root is the durable boundary, while
//! acknowledged data intents that are not covered by that root remain replayable.
//!
//! # Recovery model
//!
//! On open, `recovery` selects the newest authenticated, Pool-readable root.
//! Mutable recovery then replays eligible durable data intents through Pool
//! receipt publication before clearing them. Torn or incomplete candidates are
//! rejected or skipped according to recovery policy; `crash_recovery` contains
//! crash-matrix fixtures rather than the mounted selection authority.
//!
//! # Key types
//!
//! - [`PoolDatasetOwner`] — the one mounted owner of an imported Pool runtime
//!   and its filesystem dataset engine.
//! - [`FilesystemDatasetEngine`] — filesystem transaction, namespace, cache,
//!   and recovery state owned beside the Pool runtime.
//! - [`SharedPoolDatasetOwner`] — the single lock shared by mounted carriers.
//! - [`FileSystemError`] — error type covering I/O, integrity, and semantic errors.
//! - [`FileSystemStats`] — space usage, inode counts, and health counters.
//! - [`RootAuthenticationKey`] — cryptographic key for committed-root authentication.
//!
//! # Background services
//!
//! The userspace scheduler runs orphan reclamation, online defragmentation,
//! and optional scrub work. Mounted writeback is foreground-only: buffer
//! thresholds and sync calls route bytes through content, extent, and root
//! publication authority rather than a sidecar writeback daemon.
//!
//! ## Reclaim authority
//!
//! The mounted-pool segment-freeing authority is the receipt-bound
//! dead-object drain in `LocalObjectStore`. Older B+tree reclaim deltas alone
//! cannot authorize a physical free.
//!
//! The production reclaim chain:
//! 1. `record_reclaim_delta()` records entries in the local B+tree queue
//! 2. `tick_background_services()` Duty 2 drains the queue through
//!    `Pool::delete()` for each entry
//! 3. `Pool::delete()` durably publishes logical deletion before it removes
//!    the matching placement authority or exact physical targets
//! 4. exact removed targets enter receipt-bound object-store reclaim, whose
//!    drains free segments only after committed clearance evidence authorizes
//!    the object ids.
//!
//! With `distributed-repair`, the scrub-to-repair scheduling chain is:
//! 1. `BackgroundScrubber` periodically imports the mounted Pool topology
//!    read-only, verifies its committed roots and content through current Pool
//!    placement authority, and sets the shared `scrub_corruption_detected`
//!    flag when corruption is found.
//! 2. `tick_background_services()` Duty 3 picks up the flag, runs
//!    `repair_cycle()` (scrub → schedule → dispatch) against the live
//!    store, and clears the flag.
//! 3. `repair_cycle()` delegates to `schedule_scrub_repairs()` +
//!    `dispatch_scheduled_repairs()`, which classify violations through
//!    receipt-gated repair admission. Receiptless runtime scrub rows are
//!    reported as blocked evidence rather than synthesized repair jobs.
//!
//! # Features
//!
//! - **Snapshots**: `snapshot` module provides create/list/delete/rollback
//!   with root protection during safe local reclamation.
//! - **Send/receive**: `send_receive` implements `VFSSEND1` changed-record
//!   export/import with staging validation.
//! - **Dedup**: `dedup` provides an in-memory deduplication index.
//! - **Online verification**: `verify_online` runs a live integrity scan.
//! - **Root retention**: `plan_root_retention` evaluates root retention policy.
//! - **Crash recovery matrix**: `run_crash_recovery_matrix` exercises
//!   recovery across simulated crash points.
//!
//! # Root authentication
//!
//! The `default_root_authentication_key` function reads a
//! [`RootAuthenticationKey`] from the environment (production) or returns a
//! demo key (test builds). All recovery and verification entry-points
//! accept an explicit key parameter via `*_with_root_authentication_key`
//! variants.
//!
//! # Architecture
//!
//! [`PoolDatasetOwner`] physically owns one already-open [`PoolRuntime`] beside
//! a [`FilesystemDatasetEngine`] per mounted filesystem. [`SharedPoolDatasetOwner`]
//! selects one engine under the same lock shared by the VFS/FUSE projection, live Pool
//! administration, and any mounted block-volume carrier. Filesystem operations
//! use the dataset engine and its owning runtime; Pool lifecycle and block I/O
//! use the runtime directly instead of a filesystem-shaped forwarding surface.
//!
//! ## Type graph
//!
//! - [`PoolDatasetOwner`] — top-level mounted owner of one [`PoolRuntime`] and
//!   the live [`FilesystemDatasetEngine`] instances.
//! - [`FilesystemDatasetEngine`] — owns `FileSystemState` plus filesystem
//!   writeback, commit-group, cache, lifecycle, and recovery state.
//! - [`SharedPoolDatasetOwner`] — the sole in-process mounted-owner lock.
//! - `VfsLocalFileSystem`(crate::vfs_engine_impl::VfsLocalFileSystem) — the VFS
//!   projection; it does not own or reopen a Pool runtime.
//! - `FileSystemState` — the authoritative metadata snapshot: inode table
//!   (`inodes`), directory entries (`directories`), extent maps
//!   (`extent_maps`), quota table, space accounting, and dirty-bit tracking.
//! - [`InodeRecord`] — on-disk inode with attributes, size, nlink, and
//!   content layout pointer.
//! - `ExtentMap`(tidefs_extent_map::ExtentMap) — per-file byte-range to
//!   physical-object mapping, allocated via
//!   `ExtentAllocator`(tidefs_extent_map::ExtentAllocator).
//! - `WriteBuffer` — coalesces small writes in memory before dispatching
//!   to the object store.
//! - `DirtySet` — tracks data, metadata, and catalog dirty state per
//!   commit_group. Drives auto-commit triggers and fsync flush scope.
//! - `CommitGroupStateMachine` — transaction-group lifecycle:
//!   `Open → Syncing → Committed`.
//! - `IntentLog` — write-ahead log for data durability. On fsync, flushed
//!   entries are crash-safe; on crash recovery, replayed to the live state.
//! - `PageCache`(crate::page_cache::PageCache) — in-memory page cache
//!   indexed by (inode, offset).
//!   `DirtyPageTracker`(crate::dirty_page_tracker::DirtyPageTracker)
//!   records modified pages pending writeback.
//!
//! # Read path
//!
//! 1. **Path resolution** walks the directory tree from the root inode,
//!    resolving each component to an inode ID via
//!    `resolve_parts`(PoolDatasetOwner::resolve_parts).
//! 2. `read_file`(PoolDatasetOwner::read_file) /
//!    `read_file_range`(PoolDatasetOwner::read_file_range) call
//!    `read_content` or `read_content_range`.
//! 3. The read path overlays per-inode `WriteBuffer` segments on top
//!    of persisted content so dirty writes are visible without replacing
//!    clean gaps with zeros.
//! 4. The `ContentLayout` is read from the object store, then content
//!    objects are fetched and reassembled into the requested byte range.
//! 5. The `PageCache` stores clean pages for hot-read acceleration;
//!    cache hits avoid object-store round trips.
//! 6. BLAKE3 checksum verification runs on each content object read.
//!    Corrupt objects trigger `ContentIntegrityError` and
//!    self-healing via the `repair` module when replicas exist.
//!
//! # Write path
//!
//! The write path proceeds through three stages: **buffer**, **dispatch**,
//! **fsync**.
//!
//! **Stage 1 — Buffer** (`write_file`(PoolDatasetOwner::write_file)):
//!
//! 1. Path resolution → inode ID + [`InodeRecord`].
//! 2. Quota and space-admission checks guard against over-provisioning.
//! 3. Bytes are ingested into a per-inode `WriteBuffer`. If the
//!    buffer exceeds its flush threshold, the write triggers an immediate
//!    flush.
//! 4. Ordinary writes remain buffered/dirty. Sync durability is supplied by
//!    the fsync/O_SYNC paths, which flush dirty buffers into the normal
//!    committed-root boundary or an explicit sync-write intent.
//!
//! **Stage 2 — Dispatch** (`flush_write_buffer`(PoolDatasetOwner::flush_write_buffer)):
//!
//! 1. Buffered segments are drained from the `WriteBuffer`.
//! 2. Drained segments are assembled into content-chunk-scoped overlays so
//!    scattered page-sized dirties in the same chunk share one authoritative
//!    content rewrite. Original write ranges are then finalized through
//!    `ExtentAllocator` with BLAKE3 checksums, and the
//!    `ExtentMap`(tidefs_extent_map::ExtentMap) / inode size are updated.
//! 3. The inode is marked dirty in `DirtySet` and
//!    `FileSystemState::dirty_content`.
//! 4. The `CommitGroupStateMachine` transitions the commit_group to `Syncing` when
//!    auto-commit thresholds or an explicit fsync trigger fire.
//!
//! **Stage 3 — Fsync** (`fsync_file`(PoolDatasetOwner::fsync_file),
//! `fsync_data_only_file`(PoolDatasetOwner::fsync_data_only_file)):
//!
//! 1. Write buffer is flushed.
//! 2. **Intent-log path**: `fsync_file` flushes pending data entries to
//!    durable log storage, then folds them through Pool receipt publication
//!    into the normal committed-root boundary. `fsync_data_only_file` may
//!    instead return with the data covered by a replayable durable intent.
//! 3. **Full commit path**:
//!    `do_commit` persists dirty metadata
//!    (inodes, directories, extent maps, quota, space counters), rewrites
//!    the superblock root pointer via `publish_root_commit`, and calls
//!    [`LocalObjectStore::sync_all`].
//! 4. [`FsyncStats`] counters track fast-path vs. full-commit frequency
//!    for performance observability.
//!
//! # Crash recovery path
//!
//! On `open`(PoolDatasetOwner::open), the recovery sequence is:
//!
//! 1. **Pool open**: `default_development_pool` opens the [`LocalObjectStore`] with
//!    the requested device, encryption, and compression configuration.
//! 2. **Root select**: load the filesystem root published in the committed
//!    typed Pool catalog, or provision a missing dataset during writable open.
//! 3. **Intent-log policy**: read-only recovery preserves pending entries
//!    without replay. Mutable recovery validates the selected base and each
//!    payload, publishes receipt-backed content and a new root, then clears the
//!    covered log entries.
//! 4. **Auxiliary state load**: quota table, space counters, and orphan
//!    index are loaded from their persisted object keys.
//! 5. **Torn-tail repair**: the `recovery` module handles incomplete
//!    commits (mid-write root slots) by ignoring them — the filesystem
//!    always selects the newest *complete* commit automatically.
//! 6. **Background services**: orphan reclamation, online defragmentation,
//!    and optional scrub are started via [`tidefs_background_scheduler`].
//!
//! # Integration points
//!
//! **Upstream: FUSE daemon**
//!
//! `tidefs_posix_filesystem_adapter_daemon` implements the FUSE low-level
//! protocol. Each FUSE operation (lookup, getattr, read, write, fsync, …)
//! dispatches through the `VfsEngine` trait to
//! `VfsLocalFileSystem`(crate::vfs_engine_impl::VfsLocalFileSystem), which
//! projects filesystem operations through [`SharedPoolDatasetOwner`].
//! File-handle management is handled by
//! `FileHandleTable`(crate::open_dispatch::FileHandleTable).
//! Advisory lock operations use [`LockTracker`] from
//! `tidefs_types_vfs_core`, with thin filesystem-engine wrappers.
//!
//! **Downstream: Pool runtime and local object store**
//!
//! [`PoolDatasetOwner`] owns [`PoolRuntime`], which owns the local object store
//! and its Pool/device authority. All durable state —
//! inodes, directories, extent maps, content objects, quota tables, space
//! counters, intent-log entries, orphan indexes, and superblock root
//! pointers — is stored as keyed objects. The filesystem engine does not own
//! raw block devices or a second runtime.
//!
//! # Crash hooks
//!
//! The `crash_hooks` module exposes deterministic crash-injection points for
//! testing. Combined with fault injection in [`tidefs_local_object_store`],
//! this supports crash-recovery matrix testing.
//!
//! # Comparison to ZFS / Ceph
//!
//! - **ZFS**: ZFS bundles the filesystem, DMU, ARC, and ZIO stack into a
//!   single kernel subsystem. TideFS separates the local filesystem from
//!   the object store and I/O scheduler, enabling isolated testing of
//!   filesystem semantics without ZIO or DMU coupling.
//! - **CephFS**: CephFS clients talk to MDS daemons for metadata and RADOS
//!   for data, with no local filesystem abstraction. TideFS provides a
//!   standalone local filesystem layer that can operate independently of
//!   the distributed layer.

pub mod ack_receipt;
pub mod admission;
mod allocation;
#[cfg(feature = "data-policy")]
pub mod background_compaction;
mod background_orphan_reclamation;
pub mod capacity_authority;
mod commit_group;
mod constants;
mod content;
pub mod crash_hooks;
mod crash_recovery;
pub mod deadlist;
mod dedup;
mod dedup_refcount;
pub mod dirty_page_tracker;
pub mod encoding;
mod error;
pub mod export;
#[cfg(feature = "data-policy")]
mod extent_map_store_adapter;
mod transaction_extent_map;
mod fsck;
pub mod fuse_fsync;
mod fuse_getattr;
mod fuse_setattr;
mod fuse_statfs;
mod helpers;
mod inode_authority;
mod inode_cache;
mod intent_log;
mod namespace;
mod object_keys;
pub mod open_dispatch;
pub mod operator_properties;

mod orphan_cleanup;
pub mod page_cache;
pub mod parity_raid;
mod persistence;
pub mod posix_acl;
mod quota;
#[cfg(feature = "replication-io")]
pub mod receive_merge_planner;
#[cfg(feature = "replication-io")]
pub mod receive_persistence;
mod records;
mod reclaim_persistence;
mod recovery;
pub mod release_dispatch;
#[cfg(any(test, feature = "distributed-repair"))]
mod repair;
mod scrub;
#[cfg(feature = "distributed-repair")]
mod scrub_repair_integration;
#[cfg(feature = "replication-io")]
mod send_receive;
mod snapshot;
#[cfg(feature = "replication-io")]
pub mod vfssend2_bridge;

#[cfg(feature = "distributed-repair")]
pub mod device_removal;
#[cfg(feature = "encryption")]
pub mod encrypted_fs;
pub mod rebuild;
pub mod statfs;
mod transaction;
mod types;
pub mod vfs_engine_impl;
mod write_buffer;
mod write_buffer_space;
mod writeback;
mod xattr_dispatch;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::convert::TryFrom;
use std::fs;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard};

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static NEXT_LOCAL_DATASET_MOUNT_ID: AtomicU64 = AtomicU64::new(1);

use crate::ack_receipt::{
    LocalAckOperation, LocalAckReceipt, LocalAckReceiptLedger, LocalAckReceiptTarget,
};
use tidefs_intent_log::XattrNamespace;

use tidefs_background_scheduler::{
    BackgroundScheduler, BackgroundService, ServiceBudget, ServiceError, ServicePriority,
    TickReport,
};
use tidefs_block_allocator::TrimRequest;
#[cfg(feature = "policy-observation")]
use tidefs_claim_ledger::{ClaimClass, ClaimEntryRecord, ClaimantRef};
use tidefs_commit_group::{
    CommitGroupId, CommitGroupRecovery, CommitGroupSync, RootPointer, SyncGate,
};
use tidefs_dataset_feature_flags::{FeatureFlags, SupportedFeaturesV1};
use tidefs_dataset_lifecycle::{
    DatasetCatalog, DatasetFlags, DatasetId, DatasetLifecycle, DatasetType, PoisonNotification,
    SyncGuarantee,
};
use tidefs_dataset_properties::{
    resolve_access_readonly_for_mount_authority, resolve_space_quota_for_capacity_authority,
    PropertySet,
};
use tidefs_extent_map::ExtentAllocator;
use tidefs_local_object_store::worker_budget::WorkerBudget;
use tidefs_local_object_store::{
    device_layout::DeviceMediaClass, CompressionConfig, CrashInjectionPoint, DeviceBacking,
    DeviceClass, DeviceConfig, DeviceIoClass, DeviceKind, EncryptionConfig, IntegrityDigest64,
    IoClass, LocalObjectStore, ObjectKey, ObjectLocation, Pool, PoolConfig, PoolProperties,
    PoolRedundancyPolicy, StoreEncryptionKey, StoreError, StoreOptions, SuspectLogStats,
    DEFAULT_MAX_SEGMENT_BYTES, FILESYSTEM_RECLAIM_QUEUE_OBJECT_NAME, RECORD_OVERHEAD_BYTES,
};
use tidefs_orphan_index::OrphanIndex;
pub use tidefs_pool_runtime::ExternalMutationDeadline;
use tidefs_pool_runtime::{DatasetRootKind, PoolRuntime, PoolRuntimeError};
#[cfg(feature = "quorum-write")]
use tidefs_quorum_write_runtime::{QuorumConfig, QuorumObjectStore};
#[cfg(feature = "policy-observation")]
use tidefs_reserve_ledger::{BudgetDomain, ReserveClass};
use tidefs_space_accounting::{
    DatasetQuotaHierarchy, SpaceAccounting, SpaceDomainRegistry, StatfsResult,
};
#[cfg(feature = "policy-observation")]
use tidefs_storage_intent_core::{
    StorageIntentDomainId, StorageIntentEvidenceId, StorageIntentObjectScope,
};
use tidefs_storage_intent_core::{StorageIntentGuaranteeClass, StorageIntentRefusalReason};
#[cfg(feature = "policy-observation")]
use tidefs_storage_intent_read_serving::{
    read_serving_decide, ReadServingDecisionInput, ReadServingDecisionRecord,
    ReadServingDecisionState, StorageIntentReadSourceClass,
};
#[cfg(feature = "policy-observation")]
use tidefs_types_claim_ledger_core::{
    BudgetDomainId, ClaimEntry, ClaimId, ClaimReason, ObligationLedger, StorageAuthorityToken,
};
use tidefs_types_space_accounting_core::{
    DatasetSpaceCountersV1, DatasetSpaceUsage, PoolPhysicalCountersV1, SpaceDelta, SpaceDomainId,
};
use tidefs_types_vfs_core::{
    Errno, Generation, InodeAttr, InodeId, NodeKind, SetAttr, FALLOC_FL_COLLAPSE_RANGE,
    FALLOC_FL_INSERT_RANGE, FALLOC_FL_KEEP_SIZE, FALLOC_FL_PUNCH_HOLE, FALLOC_FL_ZERO_RANGE,
    ROOT_INODE_ID,
};
use tidefs_types_vfs_core::{LockConflict, LockRange, LockTracker, LockType};

use background_orphan_reclamation::BackgroundOrphanReclamation;
#[cfg(feature = "data-policy")]
use extent_map_store_adapter::FilesystemExtentMapStore;
#[cfg(feature = "data-policy")]
use tidefs_online_defrag::{DefragStats, OnlineDefragService};
use tidefs_reclaim_queue_core::BPlusTreeReclaimQueue;
pub use tidefs_recovery_loop::RecoveryPolicy;
#[cfg(feature = "data-policy")]
use tidefs_types_incremental_job_core::JobId;
use tidefs_types_reclaim_queue_core::ObjectKey as ReclaimObjectKey;
use tidefs_types_reclaim_queue_core::QueueFamily as ReclaimQueueFamily;
use tidefs_types_reclaim_queue_core::{QueueFamily, ReclaimQueueEntry};
use tidefs_types_vfs_owned::DirEntry as OwnedDirEntry;

pub type Result<T> = std::result::Result<T, FileSystemError>;

fn decode_feature_flags_root_record(
    bytes: &[u8],
) -> Result<tidefs_types_dataset_feature_flags_core::DatasetFeatureFlagsV1> {
    tidefs_types_dataset_feature_flags_core::DatasetFeatureFlagsV1::decode(bytes).map_err(|_| {
        FileSystemError::Decode {
            object: "dataset feature flags root record",
            reason: "invalid or unsupported feature-tree root record",
        }
    })
}

fn map_feature_flags_load_error(
    error: tidefs_dataset_feature_flags::FeatureFlagsLoadError,
) -> FileSystemError {
    match error {
        tidefs_dataset_feature_flags::FeatureFlagsLoadError::Store(error) => {
            FileSystemError::Store(error)
        }
        tidefs_dataset_feature_flags::FeatureFlagsLoadError::MissingTree { .. } => {
            FileSystemError::CorruptState {
                reason: "dataset feature-tree root resolves to a missing object",
            }
        }
        tidefs_dataset_feature_flags::FeatureFlagsLoadError::InvalidTree { .. } => {
            FileSystemError::CorruptState {
                reason: "dataset feature-tree root resolves to an invalid object",
            }
        }
    }
}

fn filesystem_reclaim_queue_object_key() -> ObjectKey {
    ObjectKey::from_name(FILESYSTEM_RECLAIM_QUEUE_OBJECT_NAME.as_bytes())
}

/// Load the mounted filesystem's exact deferred-reclaim obligations through
/// current Pool placement authority. Missing state is the pre-queue/empty
/// case; malformed bytes or uncertain receipts refuse the mount.
fn load_legacy_filesystem_reclaim_queue(
    store: &Pool,
    keyspace: FilesystemObjectKeyspace,
) -> Result<BPlusTreeReclaimQueue> {
    let Some((bytes, _receipt)) = store.get_with_current_receipt(
        DeviceIoClass::Data,
        keyspace.scope(filesystem_reclaim_queue_object_key()),
    )?
    else {
        return Ok(BPlusTreeReclaimQueue::new());
    };
    let queue =
        BPlusTreeReclaimQueue::decode(&bytes).map_err(|_| FileSystemError::CorruptState {
            reason: "mounted filesystem reclaim queue failed integrity-checked decode",
        })?;
    queue
        .validate()
        .map_err(|_| FileSystemError::CorruptState {
            reason: "mounted filesystem reclaim queue failed B+tree validation",
        })?;
    Ok(queue)
}

fn has_raw_reclaim_fallback_roots(pool: &Pool) -> bool {
    pool.any_member_has_raw_history((0..FILESYSTEM_ROOT_SLOT_COUNT).map(root_slot_object_key))
}

fn checkpoint_retirement_enabled(pool: &Pool) -> bool {
    pool.has_single_raw_checkpoint_inventory() && !has_raw_reclaim_fallback_roots(pool)
}

fn canonical_reclaim_evidence_enabled(pool: &Pool) -> bool {
    (pool.has_single_raw_checkpoint_inventory() || pool.has_complete_raw_protection_mirror())
        && !has_raw_reclaim_fallback_roots(pool)
}

// These independently decoded filesystem tables have no new state to
// publish when the currently receipted object already contains these bytes.
fn persist_latest_filesystem_table(pool: &mut Pool, key: ObjectKey, bytes: &[u8]) -> Result<()> {
    if pool.has_single_raw_checkpoint_inventory()
        && pool
            .get_with_current_receipt(DeviceIoClass::Data, key)?
            .is_some_and(|(current, _)| current == bytes)
    {
        return Ok(());
    }
    // A cached shape or one good copy is not enough: the current receipt
    // must verify both targets at this topology before we skip the write.
    if matches!(
        pool.raw_protection_identity(DeviceIoClass::Data, key),
        Some(tidefs_local_object_store::pool::RawProtectionIdentity::Mirror(_))
    )
        && pool
            .get_with_current_receipt(DeviceIoClass::Data, key)?
            .is_some_and(|(current, receipt)| {
                current == bytes
                    && receipt.epoch == pool.placement_epoch()
                    && receipt.policy == PoolRedundancyPolicy::replicated(2)
            })
    {
        return Ok(());
    }
    pool.put(DeviceIoClass::Data, key, bytes)?;
    Ok(())
}

fn pending_legacy_filesystem_reclaim_queue(
    pool: &Pool,
    keyspace: FilesystemObjectKeyspace,
    queue: &BPlusTreeReclaimQueue,
) -> Result<Option<(ObjectKey, Vec<u8>)>> {
    let encoded = queue.encode();
    let key = keyspace.scope(filesystem_reclaim_queue_object_key());
    let changed = match pool.get_with_current_receipt(DeviceIoClass::Data, key)? {
        Some((bytes, _)) => {
            let current = BPlusTreeReclaimQueue::decode(&bytes).map_err(|_| {
                FileSystemError::CorruptState {
                    reason: "mounted filesystem reclaim queue failed integrity-checked decode",
                }
            })?;
            current
                .validate()
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "mounted filesystem reclaim queue failed B+tree validation",
                })?;
            bytes != encoded
        }
        None => !queue.is_empty(),
    };
    Ok(changed.then_some((key, encoded)))
}

/// Derive the exact content keys named by one inode record. Chunk keys come
/// from the strict Pool-readable manifest, including each chunk reference's
/// own data version; they are never guessed from raw-store scans.
fn inode_content_reclaim_entries(
    store: &Pool,
    record: &InodeRecord,
    include_chunks: bool,
    keyspace: FilesystemObjectKeyspace,
) -> Result<Vec<ReclaimQueueEntry>> {
    if record.size == 0 {
        return Ok(Vec::new());
    }

    let mut keys = BTreeSet::new();
    keys.insert(keyspace.content(record.inode_id, record.data_version));
    keys.insert(keyspace.content(record.inode_id, 0));

    if include_chunks {
        match MountedContentReadAuthority::for_dataset(store, keyspace.dataset_id())
            .read_layout(record.inode_id, record)?
        {
            ContentLayout::Inline(_) => {}
            ContentLayout::Chunked(manifest) => {
                for chunk_ref in manifest
                    .chunks
                    .iter()
                    .filter(|chunk_ref| !chunk_ref.is_hole())
                {
                    keys.insert(keyspace.content_chunk(
                        manifest.inode_id,
                        chunk_ref.data_version,
                        chunk_ref.chunk_index,
                    ));
                }
            }
        }
    }

    Ok(keys
        .into_iter()
        .map(|key| {
            ReclaimQueueEntry::new(
                ReclaimObjectKey(*key.as_bytes()),
                -1,
                ReclaimQueueFamily::Extent,
            )
        })
        .collect())
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(feature = "policy-observation")]
pub struct ReadServingRuntimeRead {
    pub decision: ReadServingDecisionRecord,
    pub bytes: Option<Vec<u8>>,
}

#[cfg(feature = "policy-observation")]
impl ReadServingRuntimeRead {
    #[must_use]
    pub fn served_bytes(&self) -> Option<&[u8]> {
        self.bytes.as_deref()
    }

    #[allow(clippy::result_large_err)]
    pub fn into_bytes(self) -> Result<Vec<u8>> {
        match self.bytes {
            Some(bytes) => Ok(bytes),
            None => Err(crate::error::FileSystemError::ReadServingRefused {
                decision: Box::new(self.decision),
            }),
        }
    }
}

pub use crate::constants::*;
#[cfg(feature = "data-policy")]
pub use crate::dedup::DedupStats;
pub use crate::error::*;
pub use crate::fsck::{FsckCategory, FsckFinding, FsckReport, FsckSeverity};
use crate::orphan_cleanup::OrphanCleanupStats;
pub use crate::records::SnapshotKind;
pub use crate::snapshot::{
    BookmarkSummary, CloneSummary, HoldInfo, PromoteReport, SnapshotDescriptor,
    SnapshotRetentionPolicy, SnapshotRetentionReport,
};
#[cfg(feature = "replication-io")]
pub use crate::snapshot::{
    SnapshotDeletionDeadlistDeferral, SnapshotDeletionDeferral, SnapshotMutationApplyReport,
};
pub use crate::types::*;
#[cfg(feature = "data-policy")]
use tidefs_cleanup_engine::{CleanupEngine, JobExecutor};

use crate::allocation::*;
use crate::content::*;
use crate::crash_hooks::check_crash_hook;
pub(crate) use crate::crash_recovery::*;
use crate::dedup::DedupIndex;
pub(crate) use crate::encoding::*;
use crate::helpers::*;
pub(crate) use crate::inode_authority::DatasetInodeAuthority;
use crate::inode_cache::*;
// Intent-log sync write latency module (types used via glob re-export)
// Intent-log sync write latency module (re-exported for future use)
use crate::admission::{LocalAdmissionError, LocalAdmissionPermit, LocalWriteAdmission};
use crate::capacity_authority::{
    CapacityReservationHandle, CapacityStatfs, DatasetCapacityProjection, DatasetCapacitySnapshot,
};
pub(crate) use crate::commit_group::{
    CommitGroupConfig, CommitGroupPhase, CommitGroupStateMachine, TxnGroupId,
};
use crate::dirty_page_tracker::DirtyRange;
use crate::intent_log::*;
pub use crate::object_keys::*;
use crate::page_cache::{CachedPage, DirtyPageTracker, PageCache, PageKey};
use crate::write_buffer::{WriteBuffer, WriteBufferConfig};
use crate::writeback::DirtySet;

pub(crate) use crate::persistence::*;
pub(crate) use crate::quota::*;
use crate::records::*;
pub(crate) use crate::recovery::*;
#[cfg(feature = "distributed-repair")]
use crate::repair::{RepairLog, RepairOutcome};
#[cfg(feature = "replication-io")]
pub(crate) use crate::send_receive::*;

// Public fuzz-target entrypoints (not part of the product API).
#[doc(hidden)]
pub use crate::intent_log::fuzz_decode_intent_log_entry;
#[doc(hidden)]
#[cfg(feature = "replication-io")]
pub use crate::send_receive::fuzz_decode_receive_checkpoint;
#[cfg(feature = "replication-io")]
pub use crate::send_receive::verify_placement_stable;
#[cfg(test)]
pub fn default_root_authentication_key() -> Result<RootAuthenticationKey> {
    Ok(RootAuthenticationKey::demo_key())
}

#[cfg(not(test))]
pub fn default_root_authentication_key() -> Result<RootAuthenticationKey> {
    RootAuthenticationKey::from_environment()
}

/// Initialize and atomically publish one independent filesystem dataset.
///
/// Transaction metadata is written in the stable `DatasetId` key domain
/// before the canonical Pool root makes the catalog entry and typed semantic
/// root reachable together.
#[allow(clippy::too_many_arguments)]
pub fn create_filesystem_dataset_in_pool_runtime(
    runtime: &mut PoolRuntime,
    path: &str,
    dataset_id: DatasetId,
    properties: Vec<u8>,
    flags: DatasetFlags,
    sync_guarantee: SyncGuarantee,
    root_authentication_key: RootAuthenticationKey,
) -> Result<tidefs_pool_runtime::DatasetRootRef> {
    let state = initial_state_for_dataset(dataset_id);
    let signed = prepare_initial_filesystem_transaction(
        runtime.pool_mut(),
        &state,
        state.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID),
        root_authentication_key,
    )?;
    let root_bytes = encode_root_commit(&signed);
    Ok(runtime.create_dataset_with_root(
        path,
        dataset_id,
        DatasetType::Filesystem,
        properties,
        flags,
        sync_guarantee,
        signed.generation,
        &root_bytes,
    )?)
}

fn mounted_property_context_from_catalog(
    catalog: &DatasetCatalog,
    dataset_path: &str,
) -> Result<(PropertySet, Vec<PropertySet>)> {
    let local =
        catalog
            .get_properties(dataset_path)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "mounted dataset properties are absent from the canonical catalog",
            })?;
    let mut parent_sets = Vec::new();
    let mut current_path = dataset_path;
    while let Some((parent_path, _)) = current_path.rsplit_once('/') {
        parent_sets.push(catalog.get_properties(parent_path).map_err(|_| {
            FileSystemError::CorruptState {
                reason: "mounted dataset property ancestry is incomplete",
            }
        })?);
        current_path = parent_path;
    }
    Ok((local, parent_sets))
}

fn mounted_space_quota_from_catalog(
    catalog: &DatasetCatalog,
    dataset_path: &str,
) -> Result<Option<u64>> {
    let (local, parent_sets) = mounted_property_context_from_catalog(catalog, dataset_path)?;
    let parent_refs: Vec<&PropertySet> = parent_sets.iter().collect();
    resolve_space_quota_for_capacity_authority(&local, &parent_refs)
        .map(|input| input.quota_bytes)
        .map_err(|_| FileSystemError::CorruptState {
            reason: "mounted dataset space.quota property is invalid",
        })
}

fn mounted_access_readonly_from_catalog(
    catalog: &DatasetCatalog,
    dataset_path: &str,
) -> Result<bool> {
    let (local, parent_sets) = mounted_property_context_from_catalog(catalog, dataset_path)?;
    let parent_refs: Vec<&PropertySet> = parent_sets.iter().collect();
    resolve_access_readonly_for_mount_authority(&local, &parent_refs)
        .map(|input| input.read_only)
        .map_err(|_| FileSystemError::CorruptState {
            reason: "mounted dataset access.readonly property is invalid",
        })
}

#[cfg(test)]
mod mounted_access_readonly_catalog_tests {
    use super::*;
    use tidefs_dataset_properties::{access_readonly_property_key, PropertyValue};

    #[test]
    fn mounted_access_readonly_resolves_catalog_ancestry_and_local_override() {
        let mut catalog = DatasetCatalog::new();
        catalog
            .create(
                "root",
                DatasetId::from_bytes([1; 16]),
                DatasetType::Filesystem,
                1,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        catalog
            .create(
                "root/child",
                DatasetId::from_bytes([2; 16]),
                DatasetType::Filesystem,
                2,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();

        let key = access_readonly_property_key();
        let mut root_properties = PropertySet::new();
        root_properties.set_local(key.clone(), PropertyValue::Bool(true));
        catalog.set_properties("root", &root_properties).unwrap();
        assert!(mounted_access_readonly_from_catalog(&catalog, "root/child").unwrap());

        let mut child_properties = PropertySet::new();
        child_properties.set_local(key, PropertyValue::Bool(false));
        catalog
            .set_properties("root/child", &child_properties)
            .unwrap();
        assert!(!mounted_access_readonly_from_catalog(&catalog, "root/child").unwrap());
    }
}

pub fn audit_recovery(
    root: impl AsRef<Path>,
    options: StoreOptions,
) -> Result<RecoveryAuditReport> {
    audit_recovery_with_root_authentication_key(root, options, default_root_authentication_key()?)
}

pub fn audit_recovery_with_root_authentication_key(
    root: impl AsRef<Path>,
    options: StoreOptions,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RecoveryAuditReport> {
    let mut store = LocalFileSystem::default_development_pool(root.as_ref(), &options, None, None)?;
    let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
        &mut store,
        tidefs_pool_runtime::ROOT_DATASET_ID,
        root_authentication_key,
        RecoveryPolicy::default(),
    );
    authority.recovery_audit()
}

pub fn verify_online(
    root: impl AsRef<Path>,
    options: StoreOptions,
) -> Result<OnlineVerifierReport> {
    verify_online_with_root_authentication_key(root, options, default_root_authentication_key()?)
}

pub fn verify_online_with_root_authentication_key(
    root: impl AsRef<Path>,
    mut options: StoreOptions,
    root_authentication_key: RootAuthenticationKey,
) -> Result<OnlineVerifierReport> {
    options.repair_torn_tail = false;
    let root = root.as_ref();
    if !root.exists() {
        return Ok(OnlineVerifierReport::empty());
    }
    let mut store = LocalFileSystem::default_development_pool(root, &options, None, None)?;
    let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
        &mut store,
        tidefs_pool_runtime::ROOT_DATASET_ID,
        root_authentication_key,
        RecoveryPolicy::default(),
    );
    authority.online_verifier_report()
}
pub fn fsck(root: impl AsRef<Path>, options: StoreOptions) -> Result<FsckReport> {
    fsck_with_root_authentication_key(root, options, default_root_authentication_key()?)
}

pub fn fsck_with_root_authentication_key(
    root: impl AsRef<Path>,
    options: StoreOptions,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FsckReport> {
    let mut store = LocalObjectStore::open_with_options(root, options)?;
    crate::fsck::run_fsck(
        &mut store,
        root_authentication_key,
        RecoveryPolicy::default(),
    )
}

pub fn inspect_filesystem_content_objects(
    root: impl AsRef<Path>,
    options: StoreOptions,
) -> Result<FilesystemContentInspectionReport> {
    inspect_filesystem_content_objects_with_root_authentication_key(
        root,
        options,
        default_root_authentication_key()?,
    )
}

pub fn inspect_filesystem_content_objects_with_root_authentication_key(
    root: impl AsRef<Path>,
    mut options: StoreOptions,
    root_authentication_key: RootAuthenticationKey,
) -> Result<FilesystemContentInspectionReport> {
    options.repair_torn_tail = false;
    if let Some(mut store) = LocalObjectStore::open_read_only_with_options(&root, options.clone())?
    {
        return inspect_filesystem_content_objects_store(&mut store, root_authentication_key, None);
    }
    match LocalFileSystem::default_development_pool(root.as_ref(), &options, None, None) {
        Ok(mut pool) => inspect_filesystem_content_objects_store(
            pool.raw_primary_store_mut(),
            root_authentication_key,
            None,
        ),
        Err(_) => Ok(FilesystemContentInspectionReport::empty()),
    }
}

pub fn plan_root_retention(
    root: impl AsRef<Path>,
    options: StoreOptions,
    policy: RootRetentionPolicy,
) -> Result<RootRetentionPlan> {
    plan_root_retention_with_root_authentication_key(
        root,
        options,
        policy,
        default_root_authentication_key()?,
    )
}

pub fn plan_root_retention_with_root_authentication_key(
    root: impl AsRef<Path>,
    options: StoreOptions,
    policy: RootRetentionPolicy,
    root_authentication_key: RootAuthenticationKey,
) -> Result<RootRetentionPlan> {
    let pool = LocalFileSystem::default_development_pool(root.as_ref(), &options, None, None)?;
    let mut runtime = PoolRuntime::open(pool)?;
    let (state, current_root) = load_canonical_committed_state(&runtime, root_authentication_key)?;
    let plan = plan_root_retention_pool(runtime.pool_mut(), policy, root_authentication_key)?;
    extend_root_retention_plan_with_canonical_roots(
        &mut runtime,
        plan,
        &current_root.summary(),
        &state,
        root_authentication_key,
    )
}

pub fn run_crash_recovery_matrix(
    root: impl AsRef<Path>,
    options: StoreOptions,
) -> Result<CrashRecoveryMatrixReport> {
    run_crash_recovery_matrix_with_root_authentication_key(
        root,
        options,
        default_root_authentication_key()?,
    )
}

pub fn run_crash_recovery_matrix_with_root_authentication_key(
    root: impl AsRef<Path>,
    options: StoreOptions,
    root_authentication_key: RootAuthenticationKey,
) -> Result<CrashRecoveryMatrixReport> {
    let matrix_root = root.as_ref().to_path_buf();
    prepare_empty_crash_matrix_root(&matrix_root)?;

    let mut boundary_cases = Vec::with_capacity(CrashInjectionBoundary::ALL.len());
    for boundary in CrashInjectionBoundary::ALL {
        let case_root = matrix_root.join(boundary.stable_id());
        fs::create_dir_all(&case_root)
            .map_err(|source| fs_io_error("create_dir_all", &case_root, source))?;
        let case = run_crash_recovery_boundary_case(
            &case_root,
            options.clone(),
            boundary,
            root_authentication_key,
        )?;
        if !case.passed() {
            return Err(FileSystemError::CorruptState {
                reason: "crash matrix observed an outcome outside the allowed recovery set",
            });
        }
        boundary_cases.push(case);
    }

    let explicit_root = matrix_root.join("explicit-integrity-error");
    fs::create_dir_all(&explicit_root)
        .map_err(|source| fs_io_error("create_dir_all", &explicit_root, source))?;
    let explicit_error_case =
        run_crash_recovery_explicit_error_case(&explicit_root, options, root_authentication_key)?;
    if !explicit_error_case.passed() {
        return Err(FileSystemError::CorruptState {
            reason: "crash matrix did not observe the explicit integrity/media error case",
        });
    }

    Ok(CrashRecoveryMatrixReport {
        design_rule: PRODUCTION_RECOVERY_DOCTRINE,
        matrix_root,
        boundary_cases,
        explicit_error_case,
    })
}

#[derive(Clone, Debug)]

/// Captures old values of inodes, directories, and snapshots modified
/// during a mutation.  On commit failure the delta is used to roll back
/// each modified object to its pre-mutation state instead of restoring
/// an entire FileSystemState clone (O(dirty) instead of O(all metadata)).
struct MutationDelta {
    old_inodes: BTreeMap<InodeId, InodeRecord>,
    old_directories: BTreeMap<InodeId, BTreeMap<Vec<u8>, NamespaceEntry>>,
    old_snapshots: BTreeMap<Vec<u8>, SnapshotRecord>,
    old_lifecycle: DatasetLifecycle,
    old_generation: u64,
    old_inode_authority: DatasetInodeAuthority,
    // Side-ledger snapshots for full transaction rollback (#5980).
    // Buffered payload snapshots are lazy so metadata-only mutations do not
    // clone dirty writeback buffers.
    old_write_buffers: Option<BTreeMap<InodeId, WriteBuffer>>,
    old_buffered_write_base_records: BTreeMap<InodeId, InodeRecord>,
    old_quota_table: QuotaTable,
    old_space_accounting: SpaceAccounting,
    old_dataset_capacity: DatasetCapacitySnapshot,
    #[cfg(feature = "policy-observation")]
    old_obligation_ledger: Box<ObligationLedger>,
    old_dirty_pages: BTreeMap<InodeId, Vec<DirtyRange>>,
    old_extent_allocator: ExtentAllocator,
    old_reclaim_queue: BPlusTreeReclaimQueue,
    old_deferred_rewrite_trims: Vec<(ObjectKey, ObjectKey)>,
    intent_log_seq_at_begin: u64,
}

#[derive(Debug)]
struct CoalescedBufferedWritePatch<'a> {
    offset: u64,
    bytes: &'a [u8],
}

fn dirty_patch_batch_allocation_bytes(
    grain: u32,
    new_size: u64,
    patches: &[CoalescedBufferedWritePatch<'_>],
) -> Result<u64> {
    if new_size == 0 || patches.is_empty() {
        return Ok(0);
    }

    let mut touched_chunks = BTreeSet::new();
    for patch in patches {
        let Some((first_chunk, last_chunk)) =
            overlay_chunk_index_bounds(grain, new_size, patch.offset, patch.bytes.len())?
        else {
            continue;
        };
        for chunk_index in first_chunk..=last_chunk {
            touched_chunks.insert(chunk_index);
        }
    }

    let mut total = 0_u64;
    for chunk_index in touched_chunks {
        let chunk_len = u64::from(content_chunk_len(grain, new_size, chunk_index)?);
        total = total
            .checked_add(crate::allocation::allocation_grains_for_len(chunk_len)?)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
    }
    Ok(total)
}

/// Captures old values of inodes, directories, and snapshots
/// modified during a mutation.  On commit failure the delta is
/// used to roll back each modified object to its pre-mutation
/// state instead of restoring an entire FileSystemState clone
/// — O(dirty) instead of O(all metadata).
/// Root dataset ID used as the bridge between engine-layer
/// SpaceAccounting and the store-layer SpaceBook.  When multi-dataset
/// support is added, this must be replaced with the owning dataset ID
/// of each inode.
/// Review debt TFR-004: root identity must become dataset-scoped before
/// dataset, snapshot, or mount identity can be treated as authoritative.
const ROOT_DATASET_ID: [u8; 16] = [0u8; 16];
// Bound receipt handoff on healthy mounts even if a sustained writer leaves
// no opportunity for the idle service. Space pressure retains the full batch.
const LOCAL_RECLAIM_BATCH: usize = 1024;
const MOUNTED_RECLAIM_DEBT_THRESHOLD: usize = 1024;
const MOUNTED_RECLAIM_COMMIT_SLICE: usize = 32;
const DEFAULT_DEVELOPMENT_DEVICE_DIR: &str = ".tidefs-devices";
const DEFAULT_DEVELOPMENT_DEVICE_IMAGE: &str = "data0.img";
pub const DEFAULT_LOCAL_FILESYSTEM_DEVELOPMENT_DEVICE_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const DEVELOPMENT_DEVICE_CHURN_SLACK_DIVISOR: u64 = 4;

#[derive(Clone, Debug, Default)]
pub(crate) struct FileSystemState {
    // Review debt TFR-004: these inode, directory, and extent maps are global
    // to the mounted filesystem dataset engine, while the architecture requires explicit
    // dataset-scoped ownership before TideFS can make storage authority claims.
    inode_authority: DatasetInodeAuthority,
    generation: u64,
    inodes: Arc<BTreeMap<InodeId, InodeRecord>>,
    directories: Arc<BTreeMap<InodeId, BTreeMap<Vec<u8>, NamespaceEntry>>>,
    snapshots: BTreeMap<Vec<u8>, SnapshotRecord>,
    dirty_content: BTreeSet<InodeId>,
    dirty_inodes: BTreeSet<InodeId>,
    dirty_dirs: BTreeSet<InodeId>,
    quota_table: QuotaTable,
    space_accounting: SpaceAccounting,
    pub(crate) last_inode_write_tx: BTreeMap<InodeId, u64>,
    pub(crate) last_dir_write_tx: BTreeMap<InodeId, u64>,
    known_inode_ids: BTreeSet<InodeId>,
    corrupted_inodes: BTreeSet<InodeId>,
    /// Per-directory change-stream maps keyed by InodeId, then by dir_rev.
    change_streams: BTreeMap<InodeId, BTreeMap<u64, DirChangeRecord>>,
    /// Per-file extent maps for byte-range-to-physical mapping persistence.
    /// Keyed by InodeId; only populated for file-like inodes with allocated extents.
    pub(crate) extent_maps: Arc<Mutex<BTreeMap<InodeId, tidefs_extent_map::ExtentMap>>>,
    /// Tracks which extent maps are dirty and need persistence on next commit.
    pub(crate) dirty_extent_maps: BTreeSet<InodeId>,
    /// Birth transaction hints for immutable extent-map reuse. Each lookup
    /// still has to match the exact authenticated predecessor object.
    pub(crate) last_extent_map_write_tx: BTreeMap<InodeId, u64>,
    /// Compression policy governing content writes during persistence.
    pub(crate) content_compression_policy: ContentCompressionPolicy,
}

impl FileSystemState {
    pub(crate) fn dataset_id(&self) -> DatasetId {
        DatasetId::from_bytes(self.inode_authority.dataset_id())
    }

    pub(crate) fn next_inode_id(&self) -> InodeId {
        self.inode_authority.next_inode_id()
    }

    pub(crate) fn next_inode_id_raw(&self) -> u64 {
        self.inode_authority.next_inode_id_raw()
    }

    pub(crate) fn set_inode_authority_dataset_id(&mut self, dataset_id: [u8; 16]) {
        self.inode_authority = self.inode_authority.with_dataset_id(dataset_id);
    }

    pub(crate) fn set_inode_authority_next_inode_id(&mut self, next_inode_id: u64) {
        self.inode_authority = DatasetInodeAuthority::from_recovered_inode_ids(
            self.inode_authority.dataset_id(),
            next_inode_id,
            self.known_inode_ids.iter().copied(),
        );
    }

    pub(crate) fn allocate_inode_id(&mut self) -> InodeId {
        let inode_id = self.inode_authority.allocate();
        self.known_inode_ids.insert(inode_id);
        inode_id
    }

    pub(crate) fn observe_explicit_inode_id(&mut self, inode_id: InodeId) {
        self.inode_authority.observe_explicit_inode(inode_id);
        if inode_id.get() != 0 {
            self.known_inode_ids.insert(inode_id);
        }
    }
}

pub(crate) fn is_data_policy_feature(
    feature: &tidefs_types_dataset_feature_flags_core::FeatureName,
) -> bool {
    use tidefs_types_dataset_feature_flags_core::{
        FEATURE_COMPRESSION_LZ4, FEATURE_COMPRESSION_ZSTD,
    };

    feature.as_str() == FEATURE_COMPRESSION_LZ4
        || feature.as_str() == FEATURE_COMPRESSION_ZSTD
        || feature.as_str() == "org.tidefs:dedup"
}

pub(crate) fn feature_available_in_current_build(
    feature: &tidefs_types_dataset_feature_flags_core::FeatureName,
) -> bool {
    !is_data_policy_feature(feature) || cfg!(feature = "data-policy")
}

#[cfg(not(feature = "data-policy"))]
fn feature_flags_select_data_policy(feature_flags: &FeatureFlags) -> bool {
    feature_flags
        .all_features()
        .into_iter()
        .any(|(_class, feature, _value)| is_data_policy_feature(&feature))
}

#[cfg(not(feature = "data-policy"))]
fn properties_select_compression(props: &PropertySet) -> bool {
    use tidefs_dataset_properties::{PropertyKey, PropertySource, PropertyValue};

    let Some(entry) = props.get(&PropertyKey::new("compression.algorithm")) else {
        return false;
    };
    if !matches!(entry.source, PropertySource::Local) {
        return false;
    }
    !matches!(
        &entry.value,
        PropertyValue::String(value) if matches!(value.as_str(), "off" | "none")
    )
}

/// Resolve content compression policy from dataset feature flags.
///
/// Priority: lz4 > zstd > off. Only one algorithm is active at a time;
/// the returned policy governs all mounted-filesystem content writes.
/// This is the single live compression authority for the mounted filesystem.
/// Resolve compression policy from the dataset property `compression.algorithm`.
///
/// Returns `Ok(None)` if the property is not locally set; callers should fall
/// back to feature flags or default. A locally set value must name a supported
/// algorithm and is rejected rather than silently reinterpreted.
#[cfg(feature = "data-policy")]
fn resolve_compression_policy_from_properties(
    props: &PropertySet,
) -> Result<Option<(ContentCompressionPolicy, CompressionPolicySource)>> {
    use tidefs_dataset_properties::PropertyKey;
    let key = PropertyKey::new("compression.algorithm");
    let Some(entry) = props.get(&key) else {
        return Ok(None);
    };
    // Only use the property if it was explicitly set (Local).
    if !matches!(
        entry.source,
        tidefs_dataset_properties::PropertySource::Local
    ) {
        return Ok(None);
    }
    let algo = match &entry.value {
        tidefs_dataset_properties::PropertyValue::String(s) => s.as_str(),
        _ => {
            return Err(FileSystemError::Unsupported {
                operation: "resolve mounted compression policy",
                reason: "persisted local compression.algorithm must be a string naming off, none, lz4, zstd, or zstd-3",
            });
        }
    };
    let resolved = match algo {
        "zstd" | "zstd-3" => (
            ContentCompressionPolicy::zstd_default(),
            CompressionPolicySource::PropertyOverride,
        ),
        "lz4" => (
            ContentCompressionPolicy::lz4_default(),
            CompressionPolicySource::PropertyOverride,
        ),
        "off" | "none" => (
            ContentCompressionPolicy::off(),
            CompressionPolicySource::PropertyOverride,
        ),
        _ => {
            return Err(FileSystemError::Unsupported {
                operation: "resolve mounted compression policy",
                reason: "persisted local compression.algorithm names an unsupported algorithm; expected off, none, lz4, zstd, or zstd-3",
            });
        }
    };
    Ok(Some(resolved))
}

#[cfg(feature = "data-policy")]
fn resolve_compression_policy(feature_flags: &FeatureFlags) -> ContentCompressionPolicy {
    use tidefs_types_dataset_feature_flags_core::{
        FEATURE_COMPRESSION_LZ4, FEATURE_COMPRESSION_ZSTD,
    };
    let name_lz4 =
        tidefs_types_dataset_feature_flags_core::FeatureName::from_str(FEATURE_COMPRESSION_LZ4);
    let name_zstd =
        tidefs_types_dataset_feature_flags_core::FeatureName::from_str(FEATURE_COMPRESSION_ZSTD);
    if name_lz4.is_some_and(|n| feature_flags.is_enabled(&n)) {
        ContentCompressionPolicy::lz4_default()
    } else if name_zstd.is_some_and(|n| feature_flags.is_enabled(&n)) {
        ContentCompressionPolicy::zstd_default()
    } else {
        ContentCompressionPolicy::off()
    }
}

#[cfg(all(test, feature = "data-policy"))]
mod resolve_compression_policy_tests {
    use super::*;
    use tidefs_types_dataset_feature_flags_core::{
        FEATURE_COMPRESSION_LZ4, FEATURE_COMPRESSION_ZSTD,
    };

    fn feature(name: &str) -> tidefs_types_dataset_feature_flags_core::FeatureName {
        tidefs_types_dataset_feature_flags_core::FeatureName::from_str(name).unwrap()
    }

    #[test]
    fn no_features_returns_off() {
        let ff = FeatureFlags::new();
        let policy = resolve_compression_policy(&ff);
        assert_eq!(policy.algorithm, ContentCompressionAlgorithm::None);
    }

    #[test]
    fn zstd_feature_returns_zstd_policy() {
        let mut ff = FeatureFlags::new();
        let _ = ff.enable_feature(
            feature(FEATURE_COMPRESSION_ZSTD),
            tidefs_types_dataset_feature_flags_core::FeatureClass::RoCompat,
        );
        let policy = resolve_compression_policy(&ff);
        assert_eq!(policy.algorithm, ContentCompressionAlgorithm::Zstd);
        assert_eq!(policy.level, 3);
        assert_eq!(policy.min_savings_bytes, 32);
    }

    #[test]
    fn lz4_feature_returns_lz4_policy() {
        let mut ff = FeatureFlags::new();
        let _ = ff.enable_feature(
            feature(FEATURE_COMPRESSION_LZ4),
            tidefs_types_dataset_feature_flags_core::FeatureClass::RoCompat,
        );
        let policy = resolve_compression_policy(&ff);
        assert_eq!(policy.algorithm, ContentCompressionAlgorithm::Lz4);
        assert_eq!(policy.level, 0);
        assert_eq!(policy.min_savings_bytes, 32);
    }

    #[test]
    fn lz4_wins_over_zstd() {
        let mut ff = FeatureFlags::new();
        let _ = ff.enable_feature(
            feature(FEATURE_COMPRESSION_LZ4),
            tidefs_types_dataset_feature_flags_core::FeatureClass::RoCompat,
        );
        let _ = ff.enable_feature(
            feature(FEATURE_COMPRESSION_ZSTD),
            tidefs_types_dataset_feature_flags_core::FeatureClass::RoCompat,
        );
        let policy = resolve_compression_policy(&ff);
        assert_eq!(policy.algorithm, ContentCompressionAlgorithm::Lz4);
    }

    #[test]
    fn validate_zstd_level_in_range() {
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Zstd,
            level: 3,
            min_savings_bytes: 32,
        };
        assert!(policy.validate().is_ok());
    }

    #[test]
    fn validate_zstd_level_out_of_range_rejected() {
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Zstd,
            level: 0,
            min_savings_bytes: 32,
        };
        assert!(policy.validate().is_err());
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Zstd,
            level: 23,
            min_savings_bytes: 32,
        };
        assert!(policy.validate().is_err());
    }

    #[test]
    fn validate_lz4_level_in_range() {
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Lz4,
            level: 0,
            min_savings_bytes: 32,
        };
        assert!(policy.validate().is_ok());
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Lz4,
            level: 16,
            min_savings_bytes: 32,
        };
        assert!(policy.validate().is_ok());
    }

    #[test]
    fn validate_lz4_level_out_of_range_rejected() {
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Lz4,
            level: -1,
            min_savings_bytes: 32,
        };
        assert!(policy.validate().is_err());
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::Lz4,
            level: 17,
            min_savings_bytes: 32,
        };
        assert!(policy.validate().is_err());
    }

    #[test]
    fn validate_none_always_ok() {
        let policy = ContentCompressionPolicy {
            algorithm: ContentCompressionAlgorithm::None,
            level: 999,
            min_savings_bytes: 0,
        };
        assert!(policy.validate().is_ok());
    }

    #[test]
    fn off_policy_is_valid() {
        assert!(ContentCompressionPolicy::off().validate().is_ok());
    }

    #[test]
    fn zstd_default_policy_is_valid() {
        assert!(ContentCompressionPolicy::zstd_default().validate().is_ok());
    }

    #[test]
    fn lz4_default_policy_is_valid() {
        assert!(ContentCompressionPolicy::lz4_default().validate().is_ok());
    }

    #[test]
    fn compression_policy_report_is_public_snapshot() {
        let report =
            ContentCompressionPolicy::zstd_default().report(CompressionPolicySource::FeatureFlag);
        assert_eq!(report.algorithm, ContentCompressionAlgorithm::Zstd);
        assert_eq!(report.level, 3);
        assert_eq!(report.min_savings_bytes, 32);
        assert_eq!(report.source, CompressionPolicySource::FeatureFlag);
    }

    // ── Property-based compression resolution ───────────────────

    #[test]
    fn property_override_zstd_wins_over_feature_flags() {
        let mut props = PropertySet::new();
        props.set_local(
            tidefs_dataset_properties::PropertyKey::new("compression.algorithm"),
            tidefs_dataset_properties::PropertyValue::String("zstd".into()),
        );
        let result = resolve_compression_policy_from_properties(&props).unwrap();
        assert!(result.is_some());
        let (policy, source) = result.unwrap();
        assert_eq!(policy.algorithm, ContentCompressionAlgorithm::Zstd);
        assert_eq!(source, CompressionPolicySource::PropertyOverride);
    }

    #[test]
    fn property_override_lz4() {
        let mut props = PropertySet::new();
        props.set_local(
            tidefs_dataset_properties::PropertyKey::new("compression.algorithm"),
            tidefs_dataset_properties::PropertyValue::String("lz4".into()),
        );
        let result = resolve_compression_policy_from_properties(&props).unwrap();
        assert!(result.is_some());
        let (policy, source) = result.unwrap();
        assert_eq!(policy.algorithm, ContentCompressionAlgorithm::Lz4);
        assert_eq!(source, CompressionPolicySource::PropertyOverride);
    }

    #[test]
    fn property_override_off() {
        let mut props = PropertySet::new();
        props.set_local(
            tidefs_dataset_properties::PropertyKey::new("compression.algorithm"),
            tidefs_dataset_properties::PropertyValue::String("off".into()),
        );
        let result = resolve_compression_policy_from_properties(&props).unwrap();
        assert!(result.is_some());
        let (policy, source) = result.unwrap();
        assert_eq!(policy.algorithm, ContentCompressionAlgorithm::None);
        assert_eq!(source, CompressionPolicySource::PropertyOverride);
    }

    #[test]
    fn property_not_set_returns_none() {
        let props = PropertySet::new();
        let result = resolve_compression_policy_from_properties(&props).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn property_unknown_algorithm_is_rejected() {
        let mut props = PropertySet::new();
        props.set_local(
            tidefs_dataset_properties::PropertyKey::new("compression.algorithm"),
            tidefs_dataset_properties::PropertyValue::String("bzip2".into()),
        );
        let err = resolve_compression_policy_from_properties(&props).unwrap_err();
        assert!(matches!(err, FileSystemError::Unsupported { .. }));
        assert!(err.to_string().contains("unsupported algorithm"));
    }

    #[test]
    fn property_inherited_value_not_treated_as_override() {
        let mut props = PropertySet::new();
        props.set_with_source(
            tidefs_dataset_properties::PropertyKey::new("compression.algorithm"),
            tidefs_dataset_properties::PropertyValue::String("zstd".into()),
            tidefs_dataset_properties::PropertySource::Inherited {
                parent_dataset_id: 1,
            },
        );
        // Inherited values should not be treated as property overrides;
        // the child must explicitly set the property to override.
        let result = resolve_compression_policy_from_properties(&props).unwrap();
        assert!(result.is_none());
    }
}

#[derive(Debug)]
/// Background scrubber that periodically imports the mounted Pool topology
/// read-only and runs the online verifier to detect silent data corruption.
struct BackgroundScrubber {
    corruption_detected: Arc<AtomicBool>,
    pool_config: PoolConfig,
    pool_properties: PoolProperties,
    options: StoreOptions,
    root_authentication_key: RootAuthenticationKey,
    dataset_id: DatasetId,
    interval: Duration,
    last_scrub: Instant,
}

impl BackgroundScrubber {
    fn new(
        pool_config: PoolConfig,
        pool_properties: PoolProperties,
        options: StoreOptions,
        root_authentication_key: RootAuthenticationKey,
        dataset_id: DatasetId,
        interval: Duration,
        corruption_detected: Arc<AtomicBool>,
    ) -> Self {
        Self {
            pool_config,
            pool_properties,
            options,
            root_authentication_key,
            dataset_id,
            interval,
            last_scrub: Instant::now()
                .checked_sub(interval)
                .unwrap_or_else(Instant::now),
            corruption_detected,
        }
    }
}

impl BackgroundService for BackgroundScrubber {
    fn name(&self) -> &'static str {
        "background-scrub"
    }

    fn priority(&self) -> ServicePriority {
        // Scrub is integrity-critical: undetected corruption can propagate
        // through snapshots and send/receive streams.
        ServicePriority::Critical
    }

    fn tick(&mut self, _budget: &ServiceBudget) -> std::result::Result<TickReport, ServiceError> {
        if !self.has_work() {
            return Ok(TickReport::default());
        }

        self.last_scrub = Instant::now();

        let pool = match Pool::open_read_only_existing(
            self.pool_config.clone(),
            self.pool_properties.clone(),
            &self.options,
        ) {
            Ok(pool) => pool,
            Err(e) => {
                eprintln!(
                    "background-scrub: failed to import read-only pool at {}: {e}",
                    self.pool_config.root_path.display()
                );
                return Ok(TickReport {
                    errors: 1,
                    ..TickReport::default()
                });
            }
        };

        let runtime = match PoolRuntime::open(pool) {
            Ok(runtime) => runtime,
            Err(e) => {
                eprintln!("background-scrub: failed to load canonical Pool root: {e}");
                return Ok(TickReport {
                    errors: 1,
                    ..TickReport::default()
                });
            }
        };
        // Both root and named filesystems are published through the typed
        // Pool catalog. Raw root slots are only for recovery diagnostics.
        let verified = match crate::recovery::verify_canonical_dataset_roots(
            &runtime,
            self.dataset_id,
            self.root_authentication_key,
        ) {
            Ok(verified) => verified,
            Err(e) => {
                eprintln!("background-scrub: canonical dataset verification error: {e}");
                return Ok(TickReport {
                    errors: 1,
                    ..TickReport::default()
                });
            }
        };
        let pool = runtime.pool();
        match crate::scrub::scrub_inodes_content_with_pool_in_keyspace(
            pool.raw_primary_store(),
            &verified.state.inodes,
            Some(pool),
            FilesystemObjectKeyspace::new(self.dataset_id),
        ) {
            Ok(scrub_report) => {
                if !scrub_report.is_clean() {
                    eprintln!(
                        "background-scrub: {} corrupt, {} unreadable, {} missing-checksum blocks in {} scanned",
                        scrub_report.blocks_corrupt,
                        scrub_report.blocks_unreadable,
                        scrub_report.blocks_no_checksum,
                        scrub_report.blocks_scanned,
                    );
                    self.corruption_detected.store(true, Ordering::SeqCst);
                    for violation in &scrub_report.violations {
                        eprintln!(
                            "  background-scrub: inode={} version={} kind={:?} key={} outcome={:?}",
                            violation.block_id.inode_id,
                            violation.block_id.data_version,
                            violation.block_id.kind,
                            violation.key_hex,
                            violation.outcome,
                        );
                    }
                } else if scrub_report.blocks_scanned > 0 && scrub_report.blocks_no_checksum == 0 {
                    eprintln!(
                        "background-scrub: verified transaction {} ({} blocks scanned)",
                        verified.root.transaction_id, scrub_report.blocks_scanned,
                    );
                }
                Ok(TickReport {
                    processed: scrub_report.blocks_scanned,
                    errors: scrub_report.blocks_corrupt + scrub_report.blocks_unreadable,
                    items_consumed: scrub_report.blocks_scanned,
                    has_more: false,
                    ..TickReport::default()
                })
            }
            Err(e) => {
                eprintln!("background-scrub: content scrub error: {e}");
                Ok(TickReport {
                    errors: 1,
                    ..TickReport::default()
                })
            }
        }
    }

    fn has_work(&self) -> bool {
        self.last_scrub.elapsed() >= self.interval
    }
}

#[cfg(test)]
mod background_scrubber_tests {
    use super::*;
    use tempfile::TempDir;

    struct TwoDeviceFixture {
        _temp: TempDir,
        metadata_root: std::path::PathBuf,
        devices: Vec<std::path::PathBuf>,
    }

    fn two_device_fixture() -> TwoDeviceFixture {
        let temp = TempDir::new().expect("create background scrub fixture");
        let metadata_root = temp.path().join("metadata");
        fs::create_dir_all(&metadata_root).expect("create metadata directory");
        let devices: Vec<_> = (0..2)
            .map(|index| temp.path().join(format!("device-{index}.img")))
            .collect();
        for device in &devices {
            let file = fs::File::create(device).expect("create device image");
            file.set_len(8 * 1024 * 1024).expect("size device image");
        }
        TwoDeviceFixture {
            _temp: temp,
            metadata_root,
            devices,
        }
    }

    fn open_two_device_filesystem(fixture: &TwoDeviceFixture) -> LocalFileSystem {
        LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &fixture.metadata_root,
            LocalFileSystemOpenConfig {
                options: StoreOptions::test_fast(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: RootAuthenticationKey::demo_key(),
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: Some(&fixture.devices),
            },
        )
        .expect("open two-device filesystem")
    }

    fn commit_off_primary_content(fs: &mut LocalFileSystem) -> Vec<u8> {
        let path = "/background-scrub.bin";
        fs.create_file(path, DEFAULT_FILE_PERMISSIONS)
            .expect("create scrub fixture file");

        for attempt in 0..64_u64 {
            let payload = format!("background scrub off-primary payload {attempt}").into_bytes();
            fs.replace_file(path, &payload)
                .expect("replace scrub fixture content");
            fs.sync_all().expect("commit scrub fixture content");
            let record = fs.stat(path).expect("stat scrub fixture file");
            let manifest_key = content_object_key_for_version(record.inode_id, record.data_version);
            let manifest_receipt = fs
                .store
                .pool()
                .placement_receipt_for_key(DeviceIoClass::Data, manifest_key)
                .expect("read manifest receipt")
                .expect("manifest receipt exists");
            let ContentLayout::Chunked(manifest) = fs
                .read_committed_content_layout(record.inode_id, &record)
                .expect("read committed content layout")
            else {
                panic!("committed fixture content must use a chunk manifest");
            };
            let chunk_ref = manifest
                .chunks
                .iter()
                .find(|chunk| !chunk.is_hole())
                .expect("non-hole committed chunk");
            let chunk_key = content_chunk_object_key_for_version(
                record.inode_id,
                chunk_ref.data_version,
                chunk_ref.chunk_index,
            );
            let chunk_receipt = fs
                .store
                .pool()
                .placement_receipt_for_key(DeviceIoClass::Data, chunk_key)
                .expect("read chunk receipt")
                .expect("chunk receipt exists");
            if manifest_receipt
                .targets
                .iter()
                .all(|target| target.device_index != 0)
                && chunk_receipt
                    .targets
                    .iter()
                    .all(|target| target.device_index != 0)
            {
                assert!(fs
                    .store
                    .pool()
                    .raw_primary_store()
                    .get(manifest_key)
                    .expect("inspect raw primary manifest")
                    .is_none());
                assert!(fs
                    .store
                    .pool()
                    .raw_primary_store()
                    .get(chunk_key)
                    .expect("inspect raw primary chunk")
                    .is_none());
                return payload;
            }
        }

        panic!("deterministic placement did not reach the secondary device");
    }

    fn snapshot_devices(devices: &[std::path::PathBuf]) -> Vec<Vec<u8>> {
        devices
            .iter()
            .map(|device| fs::read(device).expect("snapshot device"))
            .collect()
    }

    #[test]
    fn block_device_background_scrub_accepts_off_primary_committed_content() {
        let fixture = two_device_fixture();
        let mut fs = open_two_device_filesystem(&fixture);
        let payload = commit_off_primary_content(&mut fs);
        let pool_config = fs.store.pool().config().clone();
        let pool_properties = fs.store.pool().properties().clone();
        let receipts_before = fs
            .store
            .pool()
            .placement_receipts(DeviceIoClass::Data)
            .expect("snapshot placement receipts");
        let devices_before = snapshot_devices(&fixture.devices);
        let corruption_detected = Arc::new(AtomicBool::new(false));
        let mut scrubber = BackgroundScrubber::new(
            pool_config,
            pool_properties,
            StoreOptions::test_fast(),
            RootAuthenticationKey::demo_key(),
            tidefs_pool_runtime::ROOT_DATASET_ID,
            Duration::ZERO,
            Arc::clone(&corruption_detected),
        );

        let report = scrubber
            .tick(&ServiceBudget::DEFAULT_TICK)
            .expect("run background scrub tick");
        assert!(report.processed > 0, "scrub must report scanned content");
        assert_eq!(report.errors, 0, "scrub report: {report:?}");
        assert!(!corruption_detected.load(Ordering::SeqCst));
        assert_eq!(
            fs.read_file("/background-scrub.bin")
                .expect("read committed content after scrub"),
            payload
        );
        assert_eq!(snapshot_devices(&fixture.devices), devices_before);
        assert_eq!(
            fs.store
                .pool()
                .placement_receipts(DeviceIoClass::Data)
                .expect("re-read placement receipts"),
            receipts_before
        );
    }

    #[test]
    fn background_scrub_refuses_missing_or_unauthenticated_dataset() {
        let fixture = two_device_fixture();
        let mut fs = open_two_device_filesystem(&fixture);
        fs.create_file("/scrub.txt", DEFAULT_FILE_PERMISSIONS)
            .unwrap();
        fs.replace_file("/scrub.txt", b"verified only with the right root")
            .unwrap();
        fs.sync_all().unwrap();
        let devices_before = snapshot_devices(&fixture.devices);
        let config = fs.store.pool().config();
        let properties = fs.store.pool().properties();
        for (dataset, key) in [
            (
                DatasetId::from_bytes([7; 16]),
                RootAuthenticationKey::demo_key(),
            ),
            (
                tidefs_pool_runtime::ROOT_DATASET_ID,
                RootAuthenticationKey::from_bytes32([0xDE; 32]),
            ),
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let report = BackgroundScrubber::new(
                config.clone(),
                properties.clone(),
                StoreOptions::test_fast(),
                key,
                dataset,
                Duration::ZERO,
                flag,
            )
            .tick(&ServiceBudget::DEFAULT_TICK)
            .unwrap();
            assert_eq!(report.processed, 0);
            assert_eq!(report.errors, 1);
        }
        assert_eq!(snapshot_devices(&fixture.devices), devices_before);
        assert_eq!(
            fs.read_file("/scrub.txt").unwrap(),
            b"verified only with the right root"
        );
    }

    #[test]
    fn block_device_background_scrub_refuses_incomplete_pool_topology() {
        let fixture = two_device_fixture();
        let mut fs = open_two_device_filesystem(&fixture);
        fs.create_file("/topology.bin", DEFAULT_FILE_PERMISSIONS)
            .expect("create topology fixture");
        fs.replace_file("/topology.bin", b"topology must be complete")
            .expect("write topology fixture");
        fs.sync_all().expect("commit topology fixture");
        let devices_before = snapshot_devices(&fixture.devices);
        let mut incomplete_config = fs.store.pool().config().clone();
        incomplete_config.devices.pop();
        let corruption_detected = Arc::new(AtomicBool::new(false));
        let mut scrubber = BackgroundScrubber::new(
            incomplete_config,
            fs.store.pool().properties().clone(),
            StoreOptions::test_fast(),
            RootAuthenticationKey::demo_key(),
            tidefs_pool_runtime::ROOT_DATASET_ID,
            Duration::ZERO,
            Arc::clone(&corruption_detected),
        );

        let report = scrubber
            .tick(&ServiceBudget::DEFAULT_TICK)
            .expect("run incomplete-topology scrub tick");
        assert_eq!(report.processed, 0);
        assert!(report.errors > 0, "incomplete topology must be an error");
        assert!(!corruption_detected.load(Ordering::SeqCst));
        assert_eq!(snapshot_devices(&fixture.devices), devices_before);
    }
}

/// Runtime that drives the [`BackgroundScheduler`] on a background thread.
///
/// Owns the scheduler and a tick thread that dispatches [`run_cycle()`] at a
/// fixed interval. All registered [`BackgroundService`] implementations receive
/// fair scheduling under the 5-stage priority model.
///
/// [`BackgroundScheduler`]: tidefs_background_scheduler::BackgroundScheduler
/// [`run_cycle()`]: tidefs_background_scheduler::BackgroundScheduler::run_cycle
/// [`BackgroundService`]: tidefs_background_scheduler::BackgroundService
#[derive(Debug)]
struct BackgroundSchedulerRuntime {
    handle: Option<thread::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
}

impl BackgroundSchedulerRuntime {
    /// Start the scheduler on a background thread ticking at `tick_interval`.
    ///
    /// The thread runs `scheduler.run_cycle()` in a loop, logging progress
    /// after each tick. It stops when [`stop()`] is called or when the
    /// runtime is dropped.
    ///
    /// [`stop()`]: BackgroundSchedulerRuntime::stop
    fn start(mut scheduler: BackgroundScheduler, tick_interval: Duration) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_clone = Arc::clone(&cancel);

        let handle = thread::spawn(move || loop {
            thread::sleep(tick_interval);
            if cancel_clone.load(Ordering::Relaxed) {
                break;
            }
            let report = scheduler.run_cycle();
            if report.services_ran > 0 {
                eprintln!(
                    "background-scheduler: ran {} services, skipped {}, budget_exhausted={:?}",
                    report.services_ran, report.services_skipped, report.budget_exhausted,
                );
            }
        });

        Self {
            handle: Some(handle),
            cancel,
        }
    }

    /// Signal the background thread to stop and join it.
    ///
    /// Safe to call multiple times; subsequent calls are no-ops.
    fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Instrumentation counters for fsync/fdatasync/flush operations.
///
/// All counters are atomic and can be read without &mut self.
#[derive(Debug, Default)]
pub struct FsyncStats {
    /// Number of fsync (full data+metadata sync) calls completed.
    pub fsync_count: AtomicU64,
    /// Number of fdatasync (data-only sync) calls completed.
    pub fdatasync_count: AtomicU64,
    /// Number of fsync_all (filesystem-wide sync) calls completed.
    pub fsync_all_count: AtomicU64,
    /// Cumulative wall-clock nanoseconds spent inside fsync operations.
    pub fsync_total_ns: AtomicU64,
    /// Cumulative wall-clock nanoseconds spent inside fdatasync operations.
    pub fdatasync_total_ns: AtomicU64,
    /// Number of fsync calls that took the intent-log fast path.
    pub fsync_intent_log_fast_path_count: AtomicU64,
    /// Number of fsync calls that fell through to do_commit().
    pub fsync_do_commit_fallback_count: AtomicU64,
    /// Number of times fsync_wait_barrier was called and waited on the sync gate.
    pub fsync_barrier_wait_count: AtomicU64,
    /// Cumulative wall-clock nanoseconds spent waiting inside fsync barrier.
    pub fsync_barrier_wait_ns: AtomicU64,
}

impl FsyncStats {
    /// Snapshot all counters as a plain struct for inspection.
    pub fn snapshot(&self) -> FsyncStatsSnapshot {
        FsyncStatsSnapshot {
            fsync_count: self.fsync_count.load(Ordering::Relaxed),
            fdatasync_count: self.fdatasync_count.load(Ordering::Relaxed),
            fsync_all_count: self.fsync_all_count.load(Ordering::Relaxed),
            fsync_total_ns: self.fsync_total_ns.load(Ordering::Relaxed),
            fdatasync_total_ns: self.fdatasync_total_ns.load(Ordering::Relaxed),
            fsync_intent_log_fast_path_count: self
                .fsync_intent_log_fast_path_count
                .load(Ordering::Relaxed),
            fsync_do_commit_fallback_count: self
                .fsync_do_commit_fallback_count
                .load(Ordering::Relaxed),
            fsync_barrier_wait_count: self.fsync_barrier_wait_count.load(Ordering::Relaxed),
            fsync_barrier_wait_ns: self.fsync_barrier_wait_ns.load(Ordering::Relaxed),
        }
    }
}

struct FileSystemNamespaceStats {
    inode_count: usize,
    directory_count: usize,
    file_count: usize,
    symlink_count: usize,
    snapshot_count: usize,
    next_inode_id: u64,
    generation: u64,
}

/// Snapshot of [`FsyncStats`] counters at a point in time.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsyncStatsSnapshot {
    pub fsync_count: u64,
    pub fdatasync_count: u64,
    pub fsync_all_count: u64,
    pub fsync_total_ns: u64,
    pub fdatasync_total_ns: u64,
    pub fsync_intent_log_fast_path_count: u64,
    pub fsync_do_commit_fallback_count: u64,
    pub fsync_barrier_wait_count: u64,
    pub fsync_barrier_wait_ns: u64,
}
/// One mounted owner of an imported Pool and one filesystem dataset engine.
///
/// `PoolDatasetOwner` physically keeps [`PoolRuntime`] and
/// [`FilesystemDatasetEngine`] as sibling components. Filesystem operations
/// coordinate both components, while live Pool administration and mounted
/// block I/O can borrow the neutral runtime directly without reopening devices
/// or forwarding through `VfsLocalFileSystem`.
///
/// # Lifecycle
///
/// 1. **Open** via [`PoolDatasetOwner::open`]: opens or creates a Pool runtime,
///    selects the newest valid committed root (or creates a fresh
///    filesystem), replays eligible intent-log data, and starts configured
///    background services.
/// 2. **Use**: path-based methods read and write filesystem state through
///    the cached inode/directory/extent structures, with writes buffered
///    per inode and flushed on fsync or auto-commit.
/// 3. **Close** via [`Drop`]: shuts down background services, commits pending
///    state best-effort, syncs the pool, and releases mount locks.
///
/// # Key internal components
///
/// - `store` — neutral Pool runtime and durable catalog/root authority.
/// - `filesystem` — filesystem transaction, namespace, cache, lifecycle, and
///   recovery engine.
/// - `extent_allocator` — maps byte ranges to physical content objects.
/// - `intent_log` — write-ahead log for crash-safe fsync semantics.
/// - `write_buffers` — per-inode coalescing buffers for small writes.
/// - `page_cache` / `dirty_page_tracker` — in-memory data cache with
///   dirty tracking and background writeback.
/// - `commit_group` — transaction group state machine driving auto-commit.
/// - `fsync_stats` — atomic instrumentation counters for durability ops.
///
/// # Concurrency
///
/// Mounted carriers share one [`SharedPoolDatasetOwner`]. The VFS adapter
/// projects filesystem operations through that lock; live administration and
/// mounted block I/O lock the same owner for one bounded operation.
#[derive(Debug)]
pub struct PoolDatasetOwner {
    store: PoolRuntime,
    filesystem: Box<FilesystemDatasetEngine>,
    parked_filesystems: BTreeMap<[u8; 16], Box<FilesystemDatasetEngine>>,
    secondary_mountpoints: BTreeMap<[u8; 16], String>,
    idle_reclaim: bool,
    write_chunk_workers: content::WriteChunkWorkers,
    scrub_workers: scrub::ScrubRepairWorkers,
    worker_budget: WorkerBudget,
}

/// Membership through a set of exact, immutable, canonical roots. Never
/// caches a candidate's mutable placement or pending deletion authority.
#[derive(Debug)]
struct IdleReclaimProtection {
    pool_generation: u64,
    keys: Arc<HashSet<ObjectKey>>,
}

#[derive(Debug)]
struct IdleReclaimPreparation {
    pool_generation: u64,
    roots: std::vec::IntoIter<CommittedRootSummary>,
    current_walk: Option<recovery::CanonicalReclaimWalk>,
    keys: HashSet<ObjectKey>,
}

/// One mounted maintenance slice. Planning does not delete any objects.
#[derive(Clone, Copy, Debug, Default)]
pub struct IdleReclaimSlice {
    pub entries_checked: usize,
    pub entries_drained: usize,
    pub checkpoint_bytes: u64,
    pub preparing: bool,
}

#[derive(Debug)]
pub struct FilesystemDatasetEngine {
    mounted_reclaim_cursor: Option<ReclaimObjectKey>,
    checkpoint_reclaim_cursor: Option<ReclaimObjectKey>,
    idle_reclaim_protection: Option<IdleReclaimProtection>,
    idle_reclaim_preparation: Option<IdleReclaimPreparation>,
    idle_reclaim_evidence: recovery::ReclaimEntryEvidence,
    publication_chunk_evidence: content::PublicationChunkEvidence,
    idle_reclaim_error: Option<FileSystemError>,
    idle_reclaim_turn_owed: bool,
    #[cfg(feature = "quorum-write")]
    quorum_store: Option<QuorumObjectStore>,
    state: FileSystemState,
    allocator_policy: LocalStorageAllocatorPolicy,
    extent_allocator: ExtentAllocator,
    root_authentication_key: RootAuthenticationKey,
    encryption_key: Option<StoreEncryptionKey>,
    dedup_index: RefCell<DedupIndex>,
    dedup_enabled: bool,
    inode_cache: RefCell<InodeCache>,
    auto_commit: bool,
    uncommitted_mutation_count: u64,
    max_uncommitted_mutations: u64,
    in_transaction: bool,
    // These floors deliberately live outside the rollbackable namespace state.
    prepared_inode_reservation_end: u64,
    prepared_inode_live_floor: u64,
    /// Armed when this mounted instance cannot determine whether its latest
    /// root publication became durable. Only reopen may clear this fence.
    mutation_requires_reopen: bool,
    /// Armed after replicated repair durably reserves or queues a
    /// pre-publication transition but returns before publishing its
    /// replacement receipt. Only the same live-owner repair carrier may
    /// resume that exact transition; every unrelated mutation must wait.
    replicated_repair_retry_only: bool,
    /// Exact canonical snapshot roots that a device-lifecycle transaction
    /// authenticated before Pool placement receipts changed. Ordinary
    /// commits leave this empty; while populated, only these predecessors may
    /// advance with the mounted filesystem root in one Pool publication.
    pending_snapshot_root_rewrites: BTreeMap<DatasetId, tidefs_pool_runtime::SnapshotRoot>,
    #[allow(dead_code)]
    // INTENT: kept for planned architecture; callers in test modules or pending wiring into FUSE dispatch
    state_before_transaction: Option<FileSystemState>,
    mutation_delta: Option<MutationDelta>,
    mutation_recorded_commit_group_write: bool,
    domain_registry: SpaceDomainRegistry,
    /// Runtime write-admission state with hard dirty-byte/op/age caps.
    /// Every dirty producer must acquire a [`LocalAdmissionPermit`] before
    /// work enters any tracked queue or buffer.
    write_admission: LocalWriteAdmission,
    /// One outstanding admission permit per dirty inode not yet committed.
    /// Contiguous writes expand the owning inode's conserved charge; newly
    /// disconnected ranges add dirty-operation debt without another slot.
    /// Permits are released when dirty_set is cleared after a successful SYNC.
    pending_permits: BTreeMap<InodeId, LocalAdmissionPermit>,
    buffered_space: BTreeMap<InodeId, write_buffer_space::BufferedClaim>,
    /// Centralised dirty-state tracker for the writeback layer (§4 of #1190).
    /// Accounts data bytes, metadata ops, inode/dir dirty sets, and catalog
    /// dirty flag.  Read by commit_group auto-sync triggers; cleared on successful SYNC.
    dirty_set: DirtySet,
    /// Per-mutation delta recording old values of modified objects.
    /// Used for O(dirty) rollback instead of O(all) state clone.
    intent_log: IntentLog,
    /// Latest local write/barrier ack receipts emitted for sync-style callers.
    ack_receipts: LocalAckReceiptLedger,
    /// Metadata-level intent-log buffer for crash-safe namespace operations
    /// (rename, link, unlink, create, etc.). Populated by mutation methods and
    /// drained by the TxgCoordinator during two-phase commit.
    intent_log_buffer: Option<std::sync::Arc<tidefs_intent_log::IntentLogBuffer>>,
    commit_group: CommitGroupStateMachine,
    #[cfg(feature = "policy-observation")]
    obligation_ledger: Box<ObligationLedger>,
    #[cfg(feature = "policy-observation")]
    budget_domain: BudgetDomain,
    auto_compaction_waste_threshold: f64,
    orphan_index: Arc<Mutex<OrphanIndex>>,
    /// Shared extent maps for background defrag service. This is the
    /// same [`Arc`] held by [`FileSystemState::extent_maps`], so defrag
    /// results are committed directly to the canonical extent maps.
    #[cfg(feature = "data-policy")]
    extent_maps_shared: Option<Arc<Mutex<BTreeMap<InodeId, tidefs_extent_map::ExtentMap>>>>,
    /// Shared statistics published by the online defrag job after each tick.
    #[cfg(feature = "data-policy")]
    online_defrag_stats: Option<Arc<Mutex<DefragStats>>>,
    feature_flags: FeatureFlags,
    content_compression_policy: ContentCompressionPolicy,
    /// Tracks where the effective compression policy was resolved from.
    #[cfg(feature = "data-policy")]
    compression_policy_source: CompressionPolicySource,
    lifecycle: DatasetLifecycle,
    background_scheduler: Option<BackgroundSchedulerRuntime>,
    /// Populated by `schedule_scrub_repairs()` with receipt-gated repair
    /// admission state. Consumed by `dispatch_scheduled_repairs()` to apply
    /// admitted repairs in priority order when receipt evidence is present.
    #[cfg(feature = "distributed-repair")]
    scrub_repair_schedule: Option<crate::scrub_repair_integration::ScrubRepairSchedule>,
    /// Shared flag set by the background scrubber when corruption is detected
    /// on-disk.  Consumed by [`tick_background_services`] Duty 3 to trigger
    /// repair scheduling and dispatch.
    scrub_corruption_detected: Option<Arc<AtomicBool>>,
    pending_orphan_deletions: Arc<Mutex<Vec<u64>>>,
    reclaim_queue: Arc<Mutex<BPlusTreeReclaimQueue>>,
    /// Deferred rewrite extent trims: (old_key, new_key) pairs where the
    /// old extent should be reclaimed once the replacement receipt is
    /// durable.  Processed by [`process_deferred_rewrite_trims`].
    deferred_rewrite_trims: Vec<(ObjectKey, ObjectKey)>,
    total_reclaim_drains: u64,
    total_reclaim_entries_drained: u64,
    page_cache: RefCell<PageCache>,
    dirty_page_tracker: RefCell<DirtyPageTracker>,
    page_reclaim_stats: RefCell<page_cache::reclaim::ReclaimStats>,
    writeback_range_tracker: Arc<Mutex<crate::dirty_page_tracker::DirtyPageTracker>>,
    lock_tracker: RefCell<LockTracker>,
    /// Runtime dataset mount/session identifier for local advisory-lock
    /// scoping. Normal mounted operation receives a committed non-zero value.
    dataset_mount_id: u64,
    pool_uuid: u64,
    /// tidefs-queue-root: local_fs.write_buffers
    /// admission: LocalAdmissionPermit  service_curve: filesystem-owned bounded work
    write_buffers: BTreeMap<InodeId, WriteBuffer>,
    /// Pool-readable inode record from before the first currently buffered
    /// write for each inode. `state.inodes` owns the live dirty metadata and
    /// content version observed by stat/readers; this map keeps content reads
    /// and writeback anchored to the last materialized Pool object until the
    /// complete inode buffer is written under that pending version.
    buffered_write_base_records: BTreeMap<InodeId, InodeRecord>,
    /// Receipt-authenticated allocation maps for unchanged live content and
    /// the exact retained-root set. This is derived mount-local state; content
    /// identity changes and explicit Pool-authority invalidation force the
    /// normal strict reads before an entry can be reused.
    authenticated_content_allocation_cache: AuthenticatedContentAllocationCache,
    write_buffer_config: WriteBufferConfig,
    fsync_stats: FsyncStats,
    /// Sync gate for TXG group commit durability fence coordination.
    /// Wakes fsync/syncfs waiters when a commit group containing their
    /// dirty data commits.
    sync_gate: SyncGate,
    /// Deferred cleanup engine for post-commit orphan drain and block
    /// reclamation. Initialised via [`with_cleanup_engine`](Self::with_cleanup_engine)
    /// and invoked after each successful commit_group commit.
    recovery_policy: RecoveryPolicy,
    /// Filesystem-dataset logical capacity, quota, reserve, and statfs
    /// projection. PoolRuntime remains the separate physical authority.
    dataset_capacity: DatasetCapacityProjection,
    /// Dataset ID of the mounted filesystem, used as the anchor for
    /// quota hierarchy ancestor-chain traversal during statfs and ENOSPC
    /// gating. Defaults to the root dataset when not explicitly set.
    mounted_dataset_id: [u8; 16],
    /// Canonical catalog path used to namespace this filesystem's snapshots.
    mounted_dataset_path: String,
    /// Optional nested dataset quota hierarchy for multi-dataset quota
    /// enforcement. When set, statfs and ENOSPC checks consult ancestor
    /// quotas. Configured by the caller (FUSE daemon or control plane)
    /// after mount.
    quota_hierarchy: Option<DatasetQuotaHierarchy>,
    /// Pre-computed parent map: dataset ID -> parent dataset ID.
    /// Built from the dataset catalog by the caller and used by
    /// statfs/ENOSPC to walk the ancestor chain.
    quota_parent_map: HashMap<[u8; 16], [u8; 16]>,
    #[cfg(feature = "data-policy")]
    cleanup_engine: Option<CleanupEngine<Box<dyn JobExecutor + Send>>>,
    /// Current placement epoch for send/receive stream attribution.
    #[cfg(feature = "replication-io")]
    placement_epoch: Option<u64>,
}

// Separate from the committed namespace/transaction graph: a successful
// content preparation must never roll back the allocator's reservation.
fn prepared_inode_reservation_key(keyspace: FilesystemObjectKeyspace) -> ObjectKey {
    keyspace.scope(ObjectKey::from_name(
        "tidefs:filesystem:prepared-inode-reservation",
    ))
}

fn read_prepared_inode_reservation(pool: &Pool, keyspace: FilesystemObjectKeyspace) -> Result<u64> {
    let key = prepared_inode_reservation_key(keyspace);
    let Some((bytes, _receipt)) = pool.get_with_current_receipt(DeviceIoClass::Metadata, key)?
    else {
        return Ok(0);
    };
    let invalid = FileSystemError::CorruptState {
        reason: "invalid prepared inode reservation floor",
    };
    let end = u64::from_le_bytes(bytes.as_slice().try_into().map_err(|_| invalid)?);
    if end <= ROOT_INODE_ID.get() + 1 {
        return Err(FileSystemError::CorruptState {
            reason: "prepared inode reservation floor is below the allocation range",
        });
    }
    Ok(end)
}

impl Deref for PoolDatasetOwner {
    type Target = FilesystemDatasetEngine;

    fn deref(&self) -> &Self::Target {
        &self.filesystem
    }
}

impl DerefMut for PoolDatasetOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.filesystem
    }
}

/// The local filesystem surface is one dataset projection of the neutral
/// Pool owner. This spelling names the same object; it is not another owner.
pub type LocalFileSystem = PoolDatasetOwner;

struct OpenFileRead {
    dataset: [u8; 16],
    inode: InodeId,
    handle: u64,
    generation: u64,
    record: InodeRecord,
    source: Arc<tidefs_local_object_store::pool::DetachedMemberSource>,
}

const OPEN_READ_VIEWS: usize = 2;
type OpenReadViews = [Option<Arc<OpenFileRead>>; OPEN_READ_VIEWS];

/// One guard for the selected dataset. Mutable access withdraws open read
/// views before it can change their namespace, layout or Pool authority.
pub struct SharedPoolOwnerGuard<'a> {
    owner: MutexGuard<'a, PoolDatasetOwner>,
    open_reads: &'a Mutex<OpenReadViews>,
}

impl Deref for SharedPoolOwnerGuard<'_> {
    type Target = PoolDatasetOwner;

    fn deref(&self) -> &Self::Target {
        &self.owner
    }
}

impl DerefMut for SharedPoolOwnerGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.open_reads.lock().unwrap().fill(None);
        &mut self.owner
    }
}

impl SharedPoolOwnerGuard<'_> {
    /// Project the same counters as FUSE statfs with the owner already held.
    pub fn status_statfs(
        &mut self,
    ) -> std::result::Result<tidefs_types_vfs_core::StatFs, tidefs_types_vfs_core::Errno> {
        // The accounting refresh changes neither the selected namespace nor
        // raw-record lifetimes. Do not use the revoking DerefMut path here.
        fuse_statfs::engine_statfs(&mut self.owner).map_err(|error| error.to_errno())
    }

    /// Idle protection planning changes only scratch state. Withdraw the open
    /// read view before any actual handoff to reclaim or physical checkpoint, not
    /// before inspecting the retained roots or advancing a planning cursor.
    pub fn idle_reclaim_slice(
        &mut self,
        max_items: usize,
        max_checks: usize,
        max_check_time: Duration,
    ) -> Result<IdleReclaimSlice> {
        let open_reads = self.open_reads;
        self.owner.idle_reclaim_slice_with_barrier(
            max_items, max_checks, max_checks, max_check_time,
            || { open_reads.lock().unwrap().fill(None); },
        )
    }

    /// Run one checkpoint handoff at a clean file durability boundary.
    /// A mounted writer can consume the whole tail without ever leaving
    /// the idle worker a turn on an unchanged root.
    fn serve_raw_file_checkpoint(&mut self) {
        if !self.owner.store.pool().has_raw_online_checkpoint_work()
            || !self.owner.store.pool().has_single_raw_checkpoint_inventory()
        {
            return;
        }
        // Each slice authenticates at most one manifest or visits at most
        // 256 strict entry reads. Cached identity checks have their own
        // visit budget. Stop at the first possible durable handoff.
        let open_reads = self.open_reads;
        for _ in 0..8 {
            let Ok(turn) = self.owner.idle_reclaim_slice_with_barrier(
                16, 256, 4096, Duration::MAX,
                || { open_reads.lock().unwrap().fill(None); },
            ) else {
                // The completed file sync is still valid. Idle reclaim has
                // fenced the owner if a later durable handoff is uncertain.
                return;
            };
            if !turn.preparing {
                return;
            }
        }
    }
}

struct NewFileImage {
    base_version: u64,
    record: InodeRecord,
    start: u64,
    bytes: Arc<Vec<u8>>,
    policy: ContentCompressionPolicy,
}

#[derive(Default)]
struct NewFilePreparationLane {
    tickets: Mutex<PreparationTickets>,
    ready: std::sync::Condvar,
}

#[derive(Default)]
struct PreparationTickets {
    serving: u64,
    next: u64,
}

impl NewFilePreparationLane {
    fn reserve(&self) -> (u64, bool) {
        let mut tickets = self.tickets.lock().unwrap();
        let ticket = tickets.next;
        // There is at most one outstanding ticket per FUSE callback.
        tickets.next = ticket.wrapping_add(1);
        (ticket, ticket == tickets.serving)
    }

    fn wait(&self, ticket: u64) {
        drop(
            self.ready
                .wait_while(self.tickets.lock().unwrap(), |tickets| tickets.serving != ticket)
                .unwrap(),
        );
    }
}

struct NewFilePreparationPermit<'a>(&'a NewFilePreparationLane);

impl Drop for NewFilePreparationPermit<'_> {
    fn drop(&mut self) {
        let mut tickets = self.0.tickets.lock().unwrap();
        tickets.serving = tickets.serving.wrapping_add(1);
        if tickets.serving != tickets.next {
            // Only the next ticket can pass, regardless of wakeup order.
            self.0.ready.notify_all();
        }
    }
}

#[derive(Default)]
struct VolumePreparationCredits {
    state: Mutex<VolumePreparationState>,
    ready: std::sync::Condvar,
}

#[derive(Default)]
struct VolumePreparationState {
    tickets: PreparationTickets,
    held: usize,
}

impl VolumePreparationCredits {
    fn acquire(&self) -> VolumePreparationPermit<'_> {
        let mut state = self.state.lock().unwrap();
        let ticket = state.tickets.next;
        // One ticket per live callback; outstanding callbacks cannot wrap the queue.
        state.tickets.next = ticket.wrapping_add(1);
        let mut state = self.ready.wait_while(state, |state| {
            state.tickets.serving != ticket || state.held == 2
        }).unwrap();
        state.held += 1;
        state.tickets.serving = state.tickets.serving.wrapping_add(1);
        if state.held < 2 && state.tickets.serving != state.tickets.next {
            self.ready.notify_all();
        }
        VolumePreparationPermit(self)
    }
}

struct VolumePreparationPermit<'a>(&'a VolumePreparationCredits);

impl Drop for VolumePreparationPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.held -= 1;
        if state.tickets.serving != state.tickets.next {
            self.0.ready.notify_all();
        }
    }
}

/// Single in-process owner shared by every carrier attached to one imported
/// Pool. The mutex contains both the neutral runtime and its mounted
/// filesystem dataset engine; there is no separately locked filesystem or
/// second Pool runtime behind this handle.
#[derive(Clone)]
pub struct SharedPoolDatasetOwner {
    owner: Arc<Mutex<PoolDatasetOwner>>,
    dataset: [u8; 16],
    read_cache_budget: tidefs_cache_core::Governor,
    member_read_workers: Arc<std::sync::OnceLock<Option<rayon::ThreadPool>>>,
    worker_budget: WorkerBudget,
    open_file_reads: Arc<Mutex<OpenReadViews>>,
    new_file_preparation: Arc<[NewFilePreparationLane; 2]>,
    volume_preparation: Arc<VolumePreparationCredits>,
    attached: bool,
}

impl SharedPoolDatasetOwner {
    #[must_use]
    pub fn new(owner: PoolDatasetOwner) -> Self {
        Self::with_read_cache_budget(owner, tidefs_cache_core::Governor::mounted_read_cache())
    }

    /// Open an ordinary Linux mount's cache envelope before serving any requests.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn new_with_host_read_cache(owner: PoolDatasetOwner) -> Self {
        Self::with_read_cache_budget(
            owner,
            tidefs_cache_core::Governor::mounted_read_cache_on_host(),
        )
    }

    fn with_read_cache_budget(
        owner: PoolDatasetOwner,
        read_cache_budget: tidefs_cache_core::Governor,
    ) -> Self {
        let dataset = owner.mounted_dataset_id();
        owner.filesystem.inode_cache.borrow_mut().set_governor(
            read_cache_budget.clone(),
            dataset.into(),
        );
        Self {
            worker_budget: owner.worker_budget.clone(),
            owner: Arc::new(Mutex::new(owner)),
            read_cache_budget,
            member_read_workers: Arc::new(std::sync::OnceLock::new()),
            open_file_reads: Arc::default(),
            new_file_preparation: Arc::default(),
            volume_preparation: Arc::default(),
            attached: false,
            dataset,
        }
    }

    /// Admission for derived clean read payloads and inode records.
    #[must_use]
    pub fn read_cache_budget(&self) -> (
        tidefs_cache_core::Governor,
        tidefs_cache_core::BudgetPartitionKey,
    ) {
        (self.read_cache_budget.clone(), self.dataset.into())
    }

    fn lock_selected(&self) -> MutexGuard<'_, PoolDatasetOwner> {
        let mut owner = self
            .owner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        owner.select_attached_filesystem(self.dataset);
        owner
    }

    pub fn borrow(&self) -> SharedPoolOwnerGuard<'_> {
        SharedPoolOwnerGuard {
            owner: self.lock_selected(),
            open_reads: &self.open_file_reads,
        }
    }

    fn member_read_record(owner: &PoolDatasetOwner, inode: InodeId) -> Result<Option<InodeRecord>> {
        let record = owner.inode(inode)?;
        if record.kind() != NodeKind::File
            || owner.filesystem.content_compression_policy.algorithm != ContentCompressionAlgorithm::None
            || owner.filesystem.dedup_enabled
            || owner.filesystem.write_buffers.contains_key(&inode)
            || owner.filesystem.state.corrupted_inodes.contains(&inode)
        {
            return Ok(None);
        }
        Ok(Some(record))
    }

    // Remember at most one inode per admitted dataset, never a byte range,
    // chunk location or payload. Select those after pinning the generation.
    fn publish_open_read(&self, inode: InodeId, handle: u64, generation: u64) {
        if !self.attached {
            return;
        }
        let owner = self.borrow();
        {
            let views = self.open_file_reads.lock().unwrap();
            if views.iter().all(Option::is_some)
                || views.iter().flatten().any(|view| view.dataset == self.dataset)
            {
                return;
            }
        }
        let Ok(Some(record)) = Self::member_read_record(&owner, inode) else { return; };
        if record.size < 256 * 1024 {
            return;
        }
        let Ok(Some(source)) = owner.store.pool().detached_member_source() else { return; };
        // The Pool owner excludes another publisher; releases can only free slots.
        let mut views = self.open_file_reads.lock().unwrap();
        let slot = views.iter_mut().find(|view| view.is_none()).expect("reserved read view capacity");
        *slot = Some(Arc::new(OpenFileRead {
            dataset: self.dataset,
            inode,
            handle,
            generation,
            record,
            source: Arc::new(source),
        }));
    }

    fn discard_open_read(&self, handle: u64) {
        if self.attached {
            let mut views = self.open_file_reads.lock().unwrap();
            if let Some(slot) = views.iter_mut().find(|view| {
                view.as_ref().is_some_and(|view| view.dataset == self.dataset && view.handle == handle)
            }) {
                *slot = None;
            }
        }
    }

    fn read_open_range(
        &self,
        inode: InodeId,
        handle: u64,
        generation: u64,
        offset: u64,
        len: usize,
    ) -> Result<Option<Vec<u8>>> {
        if !self.attached || !(256 * 1024..=1024 * 1024).contains(&len) {
            return Ok(None);
        }
        let (view, reader) = {
            let views = self.open_file_reads.lock().unwrap();
            let Some(view) = views.iter().flatten().find(|view| {
                view.dataset == self.dataset && view.inode == inode && view.handle == handle
                    && view.generation == generation
            }) else {
                return Ok(None);
            };
            // Withdrawal serializes with admission, not with disk reads.
            let Some(reader) = view.source.pin() else { return Ok(None); };
            (Arc::clone(view), reader)
        };
        let keyspace = FilesystemObjectKeyspace::new(DatasetId::from_bytes(self.dataset));
        let Some(plan) = MemberReadPlan::prepare_detached(reader, keyspace, inode, &view.record, offset, len)? else {
            return Ok(None);
        };
        self.read_admitted_member_plan(plan)
    }

    // Only these typed file operations can preserve another dataset's open
    // read view. The selected engine and content keys are dataset scoped.
    // Alternate primary roots, global mutations and reclaim still revoke.
    fn scoped_file_change<T>(
        &self,
        synchronized_file: bool,
        f: impl FnOnce(&mut PoolDatasetOwner) -> Result<T>,
    ) -> Result<T> {
        self.scoped_file_change_locked(self.lock_selected(), synchronized_file, false, f)
    }

    fn scoped_file_change_locked<T>(
        &self,
        owner: MutexGuard<'_, PoolDatasetOwner>,
        synchronized_file: bool,
        preserve_view: bool,
        f: impl FnOnce(&mut PoolDatasetOwner) -> Result<T>,
    ) -> Result<T> {
        let mut owner = SharedPoolOwnerGuard { owner, open_reads: &self.open_file_reads };
        if self.attached && !preserve_view {
            let mut views = self.open_file_reads.lock().unwrap();
            if let Some(slot) = views.iter_mut().find(|view| {
                view.as_ref().is_some_and(|view| view.dataset == self.dataset)
            }) {
                *slot = None;
            }
        } else if !self.attached && self.dataset != ROOT_DATASET_ID {
            self.open_file_reads.lock().unwrap().fill(None);
        }
        let result = f(&mut owner.owner);
        if result.is_err() {
            self.open_file_reads.lock().unwrap().fill(None);
        } else if synchronized_file {
            owner.serve_raw_file_checkpoint();
        }
        result
    }

    fn write_open_handle(
        &self,
        inode: InodeId,
        offset: &mut u64,
        append: bool,
        bytes: &[u8],
        timestamp: tidefs_inode_attributes::timestamp::TimestampPolicy,
    ) -> Result<()> {
        use tidefs_inode_attributes::timestamp::TimestampUpdate;
        self.scoped_file_change(false, |owner| {
            // Select EOF and admit the write under the same owner guard.
            if append {
                *offset = owner
                    .get_inode_by_id(inode)
                    .ok_or_else(|| FileSystemError::NotFound { path: format!("inode:{}", inode.get()) })?
                    .size;
            }
            owner.write_file_by_inode(inode, *offset, bytes)?;
            if !bytes.is_empty() {
                let _ = owner.apply_deferred_timestamp_update(inode, TimestampUpdate::Write, timestamp);
            }
            Ok(())
        })
    }

    fn punch_open_handle(
        &self,
        inode: InodeId,
        offset: u64,
        length: u64,
        timestamp: tidefs_inode_attributes::timestamp::TimestampPolicy,
    ) -> Result<()> {
        use tidefs_inode_attributes::timestamp::TimestampUpdate;
        self.scoped_file_change(false, |owner| {
            owner.punch_hole_by_inode(inode, offset, length)?;
            if owner.apply_timestamp_update(inode, TimestampUpdate::Write, timestamp).is_err() {
                // Preserve fallocate's best-effort timestamp update, but do
                // not keep admissions after a failed secondary mutation.
                self.open_file_reads.lock().unwrap().fill(None);
            }
            Ok(())
        })
    }

    fn sync_open_handle(&self, inode: InodeId, datasync: bool) -> Result<()> {
        let owner = self.lock_selected();
        // The adapter's pre-flush and this final check run separately. A
        // write may have arrived in between, so inspect the live state again.
        let preserve_view = !owner.has_buffered_file_state(inode)
            && !owner.inode_has_pending_sync_work(inode);
        self.scoped_file_change_locked(owner, true, preserve_view, |owner| {
            if datasync {
                owner.fdatasync_inode(inode, true)
            } else {
                owner.sync_inode(inode)
            }
        })
    }

    fn sync_open_directory(&self, path: &str) -> Result<()> {
        let mut owner = self.lock_selected();
        let withdraw = || self.open_file_reads.lock().unwrap().fill(None);
        owner
            .fsync_directory_with_withdrawal(path, &withdraw)
            .inspect_err(|_| withdraw())
    }

    fn flush_open_handle(&self, inode: InodeId) -> Result<()> {
        let mut owner = self.lock_selected();
        if owner.new_file_image_size(inode).is_none() {
            let preserve_view = !owner.has_buffered_file_state(inode);
            return self.scoped_file_change_locked(owner, false, preserve_view, |owner| {
                owner.flush_write_buffer(inode)
            });
        }
        // Keep one bounded image for the primary and one for any attached
        // mount. A saturated lane must not queue for credit with the owner
        // held, nor encode inline and block an already prepared close.
        let lane = &self.new_file_preparation[usize::from(self.attached)];
        let (ticket, ready) = lane.reserve();
        let permit = if ready {
            NewFilePreparationPermit(lane)
        } else {
            drop(owner);
            lane.wait(ticket);
            let permit = NewFilePreparationPermit(lane);
            owner = self.lock_selected();
            permit
        };
        let Some(image) = owner.pin_new_file(inode) else {
            drop(permit);
            let preserve_view = !owner.has_buffered_file_state(inode);
            return self.scoped_file_change_locked(owner, false, preserve_view, |owner| {
                owner.flush_write_buffer(inode)
            });
        };
        drop(owner);
        let prepared = PreparedNewFile::encode(&image.record, image.start, &image.bytes, &image.policy);
        self.scoped_file_change(false, |owner| {
            let prepared = if owner.new_file_image_is_current(inode, &image) {
                Some(prepared?)
            } else {
                None
            };
            owner.flush_write_buffer_with_prepared(inode, prepared)
        })
    }

    fn read_admitted_member_plan(&self, plan: MemberReadPlan) -> Result<Option<Vec<u8>>> {
        let Some(_permit) = self.worker_budget.try_reserve(2) else {
            return plan.read(None);
        };
        let workers = self.member_read_workers.get_or_init(|| {
            let count = std::thread::available_parallelism().ok()?.get().min(2);
            if count < 2 {
                return None;
            }
            rayon::ThreadPoolBuilder::new()
                .num_threads(count)
                .thread_name(|id| format!("tidefs-read-{id}"))
                .build().ok()
        });
        plan.read(workers.as_ref())
    }

    pub(crate) fn direct_member_read(
        &self,
        inode_id: InodeId,
        offset: u64,
        len: usize,
    ) -> Result<Vec<u8>> {
        if !self.attached || !(256 * 1024..=1024 * 1024).contains(&len) {
            return self.borrow().read_file_range_by_inode(inode_id, offset, len);
        }
        let prepared = {
            let owner = self.borrow();
            let Some(record) = Self::member_read_record(&owner, inode_id)? else {
                return owner.read_file_range_by_inode(inode_id, offset, len);
            };
            let clipped = record.size.saturating_sub(offset).min(len as u64) as usize;
            if clipped < 256 * 1024 {
                return owner.read_file_range_by_inode(inode_id, offset, len);
            }
            let reader = owner.mounted_content_reader();
            let layout = reader.read_layout(inode_id, &record)?;
            match MemberReadPlan::prepare(&reader, &layout, inode_id, &record, offset, len)? {
                Some(plan) => plan,
                // The exact committed layout and the clean inode were checked
                // under this guard. Do not retain them across an unlock.
                None if offset == 0 && len as u64 >= record.size => {
                    return reader.read_all_from_layout(layout, record.size);
                }
                None => return reader.read_range(&layout, offset, clipped),
            }
        };
        if let Some(bytes) = self.read_admitted_member_plan(prepared)? {
            return Ok(bytes);
        }
        self.borrow().read_file_range_by_inode(inode_id, offset, len)
    }

    /// Publish a mounted ublk flush under the selected authority. Eligible
    /// flushes wait for a preparation credit without holding the Pool owner.
    pub fn flush_mounted_volume(&self, volume: &mut tidefs_pool_runtime::PoolVolume) -> Result<()> {
        if volume.can_prepare_local_flush() {
            let _permit = self.volume_preparation.acquire();
            // This callback holds the volume exclusively through the wait.
            let prepared = volume.prepare_local_flush().expect("unchanged flush image");
            let mut owner = self.lock_selected();
            let mut withdraw = || self.open_file_reads.lock().unwrap().fill(None);
            let runtime = owner.pool_runtime_mut("flush Pool volume").inspect_err(|_| withdraw())?;
            // A verified singleton append changes only this volume's binding.
            // The read generation still fences physical reuse independently.
            return prepared.flush_with_withdrawal(runtime, &mut withdraw).map_err(FileSystemError::PoolRuntime);
        }
        let mut owner = self.lock_selected();
        let mut withdraw = || self.open_file_reads.lock().unwrap().fill(None);
        let runtime = owner.pool_runtime_mut("flush Pool volume").inspect_err(|_| withdraw())?;
        volume.flush_local_with_withdrawal(runtime, &mut withdraw).map_err(FileSystemError::PoolRuntime)
    }

    /// Idle services must yield rather than queue behind foreground I/O.
    pub fn try_borrow_mut(&self) -> Option<SharedPoolOwnerGuard<'_>> {
        self.try_borrow_checked().ok()
    }

    fn try_borrow_checked(&self) -> std::result::Result<SharedPoolOwnerGuard<'_>, tidefs_types_vfs_core::Errno> {
        use tidefs_types_vfs_core::Errno;
        let mut owner = self.owner.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => Errno::EBUSY,
            std::sync::TryLockError::Poisoned(_) => Errno::EIO,
        })?;
        owner.select_attached_filesystem(self.dataset);
        Ok(SharedPoolOwnerGuard { owner, open_reads: &self.open_file_reads })
    }

    pub fn borrow_mut(&self) -> SharedPoolOwnerGuard<'_> {
        self.borrow()
    }

    pub fn into_inner(self) -> PoolDatasetOwner {
        match Arc::try_unwrap(self.owner) {
            Ok(owner) => {
                let mut owner = owner
                    .into_inner()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                owner.select_attached_filesystem(self.dataset);
                owner
            }
            Err(_) => panic!("Pool dataset owner still shared"),
        }
    }

    /// Close and remove an attached secondary filesystem. The carrier must
    /// already have joined; its scoped handle is consumed before removal.
    pub fn detach_filesystem(&self, secondary: Self) -> Result<()> {
        assert!(Arc::ptr_eq(&self.owner, &secondary.owner));
        assert_ne!(self.dataset, secondary.dataset);
        let mut owner = self.borrow_mut();
        let previous = owner.mounted_dataset_id();
        owner.select_attached_filesystem(secondary.dataset);
        let result = owner.close_selected_filesystem(false);
        owner.select_attached_filesystem(previous);
        owner.parked_filesystems.remove(&secondary.dataset);
        owner.secondary_mountpoints.remove(&secondary.dataset);
        result
    }

    /// Publish or withdraw the path of a secondary FUSE carrier.
    pub fn set_secondary_mountpoint(&self, path: Option<String>) {
        let mut owner = self.borrow_mut();
        if let Some(path) = path {
            owner.secondary_mountpoints.insert(self.dataset, path);
        } else {
            owner.secondary_mountpoints.remove(&self.dataset);
        }
    }

    /// Open an independent filesystem against this same live Pool runtime.
    pub fn attach_filesystem(&self, path: &str, read_only: bool) -> Result<Self> {
        let dataset = self
            .borrow_mut()
            .attach_filesystem_engine(path, read_only, &self.read_cache_budget)?;
        Ok(Self {
            owner: Arc::clone(&self.owner),
            worker_budget: self.worker_budget.clone(),
            read_cache_budget: self.read_cache_budget.clone(),
            member_read_workers: Arc::clone(&self.member_read_workers),
            open_file_reads: Arc::clone(&self.open_file_reads),
            new_file_preparation: Arc::clone(&self.new_file_preparation),
            volume_preparation: Arc::clone(&self.volume_preparation),
            attached: true,
            dataset,
        })
    }
}

struct MountedRawStoreDiagnostics<'a> {
    store: &'a LocalObjectStore,
    keyspace: FilesystemObjectKeyspace,
}

impl MountedRawStoreDiagnostics<'_> {
    fn dataset_space_usage(&self, dataset_id: [u8; 16]) -> Option<DatasetSpaceUsage> {
        self.store.get_dataset_usage(dataset_id)
    }

    fn verify_file_checksum_tree(
        &self,
        record: &InodeRecord,
        block_size: usize,
    ) -> Result<Option<bool>> {
        let key = self.keyspace.content(record.inode_id, record.data_version);
        let Some(tree) = self.store.get_checksum_tree(key, block_size)? else {
            return Ok(None);
        };
        Ok(self.store.verify_checksum_tree(key, &tree).map(Some)?)
    }

    fn suspect_log_stats(&self) -> SuspectLogStats {
        self.store.suspect_log().stats()
    }

    fn committed_root_pointer(&self) -> RootPointer {
        self.store.txg_manager().committed_root()
    }

    #[cfg(test)]
    fn contains_transaction_superblock(&self, transaction_id: u64) -> bool {
        self.store
            .contains_key(self.keyspace.transaction_superblock(transaction_id))
    }

    #[cfg(test)]
    fn scrub_mounted_content(
        &self,
        inodes: &BTreeMap<InodeId, InodeRecord>,
    ) -> Result<crate::scrub::ScrubReport> {
        crate::scrub::scrub_inodes_content_with_pool_in_keyspace(
            self.store,
            inodes,
            None,
            self.keyspace,
        )
    }

    #[cfg(test)]
    fn scrub_content_chunk(
        &self,
        record: &InodeRecord,
        chunk_ref: &crate::records::ContentChunkRef,
    ) -> crate::scrub::ScrubBlockOutcome {
        crate::scrub::scrub_content_chunk_in_keyspace(
            self.store,
            record.inode_id,
            record,
            chunk_ref,
            self.keyspace,
        )
    }
}

#[derive(Default)]
struct RewriteTrimPlan {
    trimmable: Vec<ObjectKey>,
    deferred: Vec<(ObjectKey, ObjectKey)>,
    replaced_data_bytes: u64,
}

/// Configuration for authenticated filesystem open paths.
pub struct LocalFileSystemOpenConfig<'a> {
    pub options: StoreOptions,
    pub allocator_policy: LocalStorageAllocatorPolicy,
    pub root_authentication_key: RootAuthenticationKey,
    pub encryption: Option<EncryptionConfig>,
    pub compression: Option<CompressionConfig>,
    pub log_device_device_path: Option<std::path::PathBuf>,
    pub recovery_policy: RecoveryPolicy,
    pub block_devices: Option<&'a [std::path::PathBuf]>,
}

/// Read-only inputs for resolving mounted access policy before filesystem
/// recovery authority is selected.
pub struct MountedAccessReadonlyProbeConfig<'a> {
    /// Supplies filesystem root authentication for writable mount recovery
    /// preflight. Offline policy inspection leaves this unset.
    pub pending_removal_recovery_key: Option<RootAuthenticationKey>,
    /// Read-only object-store options used during canonical catalog loading.
    pub options: StoreOptions,
    /// Capacity geometry needed to locate a development Pool image.
    pub allocator_policy: LocalStorageAllocatorPolicy,
    /// Optional device encryption configuration, subject to mounted transform refusal.
    pub encryption: Option<EncryptionConfig>,
    /// Optional device compression configuration, subject to mounted transform refusal.
    pub compression: Option<CompressionConfig>,
    /// Explicit Pool devices, or the existing hidden development device when absent.
    pub block_devices: Option<&'a [std::path::PathBuf]>,
}

/// Result of probing the canonical Pool catalog for mounted read-only access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MountedAccessReadonlyProbe {
    /// The Pool exists but has no published catalog or filesystem root yet.
    NoPublishedCatalog,
    /// A valid existing catalog has no root filesystem. A writable root mount
    /// can add it without altering the existing datasets.
    MissingRootFilesystem,
    /// The selected filesystem has a resolved local, inherited, or default
    /// `access.readonly` value.
    Resolved(bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MountedOpenRecoveryTransformMode {
    RawOnlyNoDeviceTransforms,
}

const MOUNTED_RECOVERY_TRANSFORM_ORDERING: &str =
    "plaintext identity -> compression frame -> encryption frame -> checksum -> raw media bytes";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MountedMetadataIntentTransformMode {
    MetadataRawOnlyNoDeviceTransforms,
}

/// Mounted authority for replayable metadata-only intent records.
///
/// Namespace-create entries contain directory-entry and inode metadata;
/// metadata-setattr entries contain the post-setattr inode record and logical
/// size. Neither carries mounted file payload bytes. Mounted open already
/// rejects configured device transforms, so this authority may append those
/// records through the intent log's raw-state authority without implying
/// mounted compression or encryption support. Explicit durable callers append
/// and sync immediately; ordinary asynchronous VFS mutations use the intent
/// log's bounded group commit and rely on fsync, syncfs, commit-group close, or
/// clean mounted-owner close for the stronger committed-root boundary.
pub(crate) struct MountedMetadataIntentRawStateAuthority<'a> {
    intent_log: &'a mut IntentLog,
    store: &'a mut Pool,
    transform_mode: MountedMetadataIntentTransformMode,
}

impl<'a> MountedMetadataIntentRawStateAuthority<'a> {
    fn raw_metadata_only(intent_log: &'a mut IntentLog, store: &'a mut Pool) -> Self {
        let authority = Self {
            intent_log,
            store,
            transform_mode: MountedMetadataIntentTransformMode::MetadataRawOnlyNoDeviceTransforms,
        };
        debug_assert_eq!(
            authority.transform_mode(),
            MountedMetadataIntentTransformMode::MetadataRawOnlyNoDeviceTransforms
        );
        debug_assert_eq!(
            authority.transform_ordering_boundary(),
            MOUNTED_RECOVERY_TRANSFORM_ORDERING
        );
        authority
    }

    fn transform_mode(&self) -> MountedMetadataIntentTransformMode {
        self.transform_mode
    }

    fn transform_ordering_boundary(&self) -> &'static str {
        MOUNTED_RECOVERY_TRANSFORM_ORDERING
    }

    #[cfg(test)]
    fn append_create_and_sync(
        &mut self,
        intent: NamespaceCreateIntentRecord,
        root_anchor: IntentLogRootAnchor,
        timestamp_ns: u64,
    ) -> Result<bool> {
        self.append_and_sync(
            IntentLogEntryKind::NamespaceCreateIntent(intent),
            root_anchor,
            timestamp_ns,
        )
    }

    #[cfg(test)]
    fn append_setattr_and_sync(
        &mut self,
        updated_inode: InodeRecord,
        root_anchor: IntentLogRootAnchor,
        timestamp_ns: u64,
    ) -> Result<bool> {
        self.append_and_sync(
            IntentLogEntryKind::MetadataSetattrIntent(updated_inode),
            root_anchor,
            timestamp_ns,
        )
    }

    fn append_create_for_group_commit(
        &mut self,
        intent: NamespaceCreateIntentRecord,
        root_anchor: IntentLogRootAnchor,
        timestamp_ns: u64,
    ) -> Result<IntentLogReplyState> {
        self.append_for_group_commit(
            IntentLogEntryKind::NamespaceCreateIntent(intent),
            root_anchor,
            timestamp_ns,
        )
    }

    fn append_setattr_for_group_commit(
        &mut self,
        updated_inode: InodeRecord,
        root_anchor: IntentLogRootAnchor,
        timestamp_ns: u64,
    ) -> Result<IntentLogReplyState> {
        self.append_for_group_commit(
            IntentLogEntryKind::MetadataSetattrIntent(updated_inode),
            root_anchor,
            timestamp_ns,
        )
    }

    fn append_for_group_commit(
        &mut self,
        entry_kind: IntentLogEntryKind,
        root_anchor: IntentLogRootAnchor,
        timestamp_ns: u64,
    ) -> Result<IntentLogReplyState> {
        let accepted = self.intent_log.append(
            self.store.raw_primary_store_mut(),
            entry_kind,
            root_anchor,
            timestamp_ns,
        )?;
        if !accepted {
            return Ok(IntentLogReplyState::Refused);
        }
        if self.intent_log.pending_flush_count() == 0 {
            Ok(IntentLogReplyState::IntentDurable)
        } else {
            Ok(IntentLogReplyState::ReplyEligible)
        }
    }

    #[cfg(test)]
    fn append_and_sync(
        &mut self,
        entry_kind: IntentLogEntryKind,
        root_anchor: IntentLogRootAnchor,
        timestamp_ns: u64,
    ) -> Result<bool> {
        let accepted = self.intent_log.append(
            self.store.raw_primary_store_mut(),
            entry_kind,
            root_anchor,
            timestamp_ns,
        )?;
        if accepted {
            self.intent_log.sync(self.store.raw_primary_store_mut())?;
        }
        Ok(accepted)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MountedCommittedRootRepairTransformMode {
    MetadataRawOnlyPoolContentNoDeviceTransforms,
}

pub(crate) struct MountedCommittedRootRepairAuthority<'a> {
    pool: &'a mut Pool,
    root_authentication_key: RootAuthenticationKey,
    transform_mode: MountedCommittedRootRepairTransformMode,
}

impl<'a> MountedCommittedRootRepairAuthority<'a> {
    fn pool_content(pool: &'a mut Pool, root_authentication_key: RootAuthenticationKey) -> Self {
        Self {
            pool,
            root_authentication_key,
            transform_mode:
                MountedCommittedRootRepairTransformMode::MetadataRawOnlyPoolContentNoDeviceTransforms,
        }
    }

    fn transform_mode(&self) -> MountedCommittedRootRepairTransformMode {
        self.transform_mode
    }

    fn transform_ordering_boundary(&self) -> &'static str {
        MOUNTED_RECOVERY_TRANSFORM_ORDERING
    }

    fn recovery_probe_report(&mut self) -> Result<RecoveryProbeReport> {
        recovery_probe_pool(&mut *self.pool, self.root_authentication_key)
    }

    fn recovery_audit(&mut self) -> Result<RecoveryAuditReport> {
        audit_recovery_pool(&mut *self.pool, self.root_authentication_key)
    }

    fn online_verifier_report(&mut self) -> Result<OnlineVerifierReport> {
        verify_online_pool(&mut *self.pool, self.root_authentication_key)
    }

    #[cfg(test)]
    fn root_retention_plan(&mut self, policy: RootRetentionPolicy) -> Result<RootRetentionPlan> {
        plan_root_retention_pool(&mut *self.pool, policy, self.root_authentication_key)
    }

    fn root_slot_locations_for_summary(
        &self,
        expected: &CommittedRootSummary,
    ) -> Result<Vec<ObjectLocation>> {
        root_slot_locations_for_summary(self.pool.raw_primary_store(), expected)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MountedMetadataFallbackTransformMode {
    /// Inode and directory metadata records are raw-only; device-level
    /// transforms are not applied and the fail-closed guard remains.
    RawMetadataOnlyNoDeviceTransforms,
}

/// Authority for mounted inode/directory metadata fallback reads.
///
/// When a mounted inode or directory metadata record is not in the in-memory
/// cache, this authority recovers it from the raw primary store. Its
/// `transform_mode` records that these reads are raw-only metadata in the
/// current fail-closed transform mode. Device-level compression/encryption
/// claims remain blocked while this path is used for mounted reads.
///
/// This authority is deliberately narrower than [`MountedOpenRecoveryAuthority`]:
/// it only handles the fallback read path for inode and directory records that
/// have not been loaded into the in-memory state, and it does not own pool
/// creation, committed-root selection, or log replay.
pub(crate) struct MountedMetadataFallbackAuthority<'a> {
    store: &'a LocalObjectStore,
    keyspace: FilesystemObjectKeyspace,
    transform_mode: MountedMetadataFallbackTransformMode,
}

impl<'a> MountedMetadataFallbackAuthority<'a> {
    pub(crate) fn raw_metadata_only(
        store: &'a LocalObjectStore,
        keyspace: FilesystemObjectKeyspace,
    ) -> Self {
        Self {
            store,
            keyspace,
            transform_mode: MountedMetadataFallbackTransformMode::RawMetadataOnlyNoDeviceTransforms,
        }
    }

    pub(crate) fn transform_mode(&self) -> MountedMetadataFallbackTransformMode {
        self.transform_mode
    }

    /// Fail closed until TFR-006 moves mounted content and recovery paths
    /// past the raw-store inventory and a production metadata authority
    /// can route inode/directory reads through the ordered transform
    /// contract.
    pub(crate) fn read_inode_bytes(&self, inode_id: InodeId) -> Result<Option<Vec<u8>>> {
        Ok(self.store.get(self.keyspace.inode(inode_id))?)
    }

    /// Fail closed until TFR-006 moves mounted content and recovery paths
    /// past the raw-store inventory and a production metadata authority
    /// can route directory reads through the ordered transform contract.
    pub(crate) fn read_directory_bytes(&self, inode_id: InodeId) -> Result<Option<Vec<u8>>> {
        Ok(self.store.get(self.keyspace.directory(inode_id))?)
    }
}

pub(crate) struct MountedOpenRecoveryAuthority<'a> {
    store: &'a mut Pool,
    keyspace: FilesystemObjectKeyspace,
    root_authentication_key: RootAuthenticationKey,
    recovery_policy: RecoveryPolicy,
    transform_mode: MountedOpenRecoveryTransformMode,
}

impl<'a> MountedOpenRecoveryAuthority<'a> {
    pub(crate) fn reject_device_transforms(
        encryption: Option<&EncryptionConfig>,
        compression: Option<&CompressionConfig>,
    ) -> Result<()> {
        if encryption.is_some() || compression.is_some() {
            return Err(FileSystemError::Unsupported {
                operation: "local filesystem device transforms",
                reason: "device-level compression/encryption is blocked by the TFR-006 raw-store inventory while mounted open/recovery uses the raw-only transform authority and other blocked production rows remain",
            });
        }
        Ok(())
    }

    fn raw_only_for_dataset(
        store: &'a mut Pool,
        dataset_id: DatasetId,
        root_authentication_key: RootAuthenticationKey,
        recovery_policy: RecoveryPolicy,
    ) -> Self {
        Self {
            store,
            keyspace: FilesystemObjectKeyspace::new(dataset_id),
            root_authentication_key,
            recovery_policy,
            transform_mode: MountedOpenRecoveryTransformMode::RawOnlyNoDeviceTransforms,
        }
    }

    #[cfg(test)]
    fn raw_only(
        store: &'a mut Pool,
        root_authentication_key: RootAuthenticationKey,
        recovery_policy: RecoveryPolicy,
    ) -> Self {
        Self::raw_only_for_dataset(
            store,
            tidefs_pool_runtime::ROOT_DATASET_ID,
            root_authentication_key,
            recovery_policy,
        )
    }

    fn transform_mode(&self) -> MountedOpenRecoveryTransformMode {
        self.transform_mode
    }

    fn transform_ordering_boundary(&self) -> &'static str {
        MOUNTED_RECOVERY_TRANSFORM_ORDERING
    }

    fn raw_recovery_store(&self) -> &LocalObjectStore {
        self.store.raw_primary_store()
    }

    fn committed_root_repair_authority(&mut self) -> MountedCommittedRootRepairAuthority<'_> {
        let root_authentication_key = self.root_authentication_key;
        let authority = MountedCommittedRootRepairAuthority::pool_content(
            &mut *self.store,
            root_authentication_key,
        );
        debug_assert_eq!(
            authority.transform_mode(),
            MountedCommittedRootRepairTransformMode::MetadataRawOnlyPoolContentNoDeviceTransforms
        );
        debug_assert_eq!(
            authority.transform_ordering_boundary(),
            MOUNTED_RECOVERY_TRANSFORM_ORDERING
        );
        authority
    }

    fn recovery_probe_report(&mut self) -> Result<RecoveryProbeReport> {
        if self.keyspace.dataset_id() != tidefs_pool_runtime::ROOT_DATASET_ID {
            return Err(FileSystemError::Unsupported {
                operation: "root-slot recovery probe for a named filesystem dataset",
                reason: "named filesystem diagnostics require the canonical typed dataset root",
            });
        }
        self.committed_root_repair_authority()
            .recovery_probe_report()
    }

    fn recovery_audit(&mut self) -> Result<RecoveryAuditReport> {
        if self.keyspace.dataset_id() != tidefs_pool_runtime::ROOT_DATASET_ID {
            return Err(FileSystemError::Unsupported {
                operation: "root-slot recovery audit for a named filesystem dataset",
                reason: "named filesystem diagnostics require the canonical typed dataset root",
            });
        }
        self.committed_root_repair_authority().recovery_audit()
    }

    fn online_verifier_report(&mut self) -> Result<OnlineVerifierReport> {
        if self.keyspace.dataset_id() != tidefs_pool_runtime::ROOT_DATASET_ID {
            return Err(FileSystemError::Unsupported {
                operation: "root-slot online verifier for a named filesystem dataset",
                reason: "named filesystem diagnostics require the canonical typed dataset root",
            });
        }
        self.committed_root_repair_authority()
            .online_verifier_report()
    }

    fn root_retention_plan(&mut self, policy: RootRetentionPolicy) -> Result<RootRetentionPlan> {
        plan_root_retention_pool(&mut *self.store, policy, self.root_authentication_key)
    }

    fn root_slot_locations_for_summary(
        &mut self,
        expected: &CommittedRootSummary,
    ) -> Result<Vec<ObjectLocation>> {
        self.committed_root_repair_authority()
            .root_slot_locations_for_summary(expected)
    }

    fn load_committed_root_state(&mut self, root: &RootCommitRecord) -> Result<FileSystemState> {
        load_state_from_transaction_pool_for_dataset(
            &mut *self.store,
            self.keyspace.dataset_id(),
            root,
            self.root_authentication_key,
        )
    }

    #[cfg(test)]
    fn load_or_initialize_state(&mut self) -> Result<FileSystemState> {
        let root_authentication_key = self.root_authentication_key;
        let recovery_policy = self.recovery_policy;
        match load_latest_committed_state_pool(
            &mut *self.store,
            root_authentication_key,
            recovery_policy,
        )? {
            Some(state) => Ok(state),
            None => {
                if !recovery_policy.allows_any_mutation() {
                    return Err(FileSystemError::CorruptState {
                        reason: "read-only open requires an existing committed filesystem root",
                    });
                }
                let state = initial_state();
                persist_state_with_pool(&mut *self.store, &state, root_authentication_key)?;
                Ok(state)
            }
        }
    }

    fn load_operational_intent_log(&self) -> Result<IntentLog> {
        IntentLog::load_for_dataset(self.raw_recovery_store(), self.keyspace.dataset_id())
    }

    fn load_quota_table(&self) -> QuotaTable {
        match self
            .store
            .primary_store()
            .get(self.keyspace.scope(quota_table_object_key()))
        {
            Ok(Some(bytes)) => QuotaTable::decode(&bytes).unwrap_or_else(|e| {
                eprintln!("warning: quota table decode failed: {e}; starting empty");
                QuotaTable::new()
            }),
            Ok(None) => QuotaTable::new(),
            Err(e) => {
                eprintln!("warning: quota table load failed: {e}; starting empty");
                QuotaTable::new()
            }
        }
    }

    fn load_orphan_index(&self) -> OrphanIndex {
        match self.store.primary_store().get(self.keyspace.orphan_index()) {
            Ok(Some(bytes)) => match OrphanIndex::recover_from_log(&bytes) {
                Ok((idx, corrupted)) => {
                    if !corrupted.is_empty() {
                        eprintln!(
                            "warning: {} orphan index entries had checksum failures; skipped",
                            corrupted.len()
                        );
                    }
                    idx
                }
                Err(e) => {
                    eprintln!("warning: orphan index recovery failed ({e}); starting empty");
                    OrphanIndex::new()
                }
            },
            Ok(None) => OrphanIndex::new(),
            Err(e) => {
                eprintln!("warning: orphan index load failed ({e}); starting empty");
                OrphanIndex::new()
            }
        }
    }

    fn recover_commit_group_generation(&self, generation: u64) -> u64 {
        let mut recovered_generation = generation;
        if self.recovery_policy.allows_replay() {
            match CommitGroupRecovery::recover(self.raw_recovery_store()) {
                Ok(recovery) => {
                    let recovered_commit_group = recovery.next_commit_group_id.0;
                    if recovered_commit_group > recovered_generation {
                        recovered_generation = recovered_commit_group;
                    }
                    if !recovery.replayed_commit_groups.is_empty() {
                        eprintln!(
                        "commit_group recovery: replayed {} torn commit_group(s), recovered {} object key(s)",
                        recovery.replayed_commit_groups.len(),
                        recovery.committed_keys.len(),
                    );
                    }
                    if !recovery.torn_commit_groups.is_empty() {
                        eprintln!(
                        "commit_group recovery: {} torn commit_group(s) could not be replayed (corrupt or missing payload)",
                        recovery.torn_commit_groups.len(),
                    );
                    }
                }
                Err(e) => {
                    eprintln!(
                        "warning: commit_group recovery failed: {e:?}; continuing without replay"
                    );
                }
            }
        } else {
            eprintln!(
                "recovery: policy={} skips commit_group journal recovery",
                self.recovery_policy.label(),
            );
        }
        recovered_generation
    }

    fn has_pending_device_removal(&self) -> Result<bool> {
        Ok(self.store.pending_device_removal_path()?.is_some())
    }

    fn has_device_replacement_predecessor_resume(&self) -> bool {
        self.store.has_device_replacement_predecessor_resume()
    }

    fn committed_content_used_bytes(&self, state: &FileSystemState) -> Result<u64> {
        if let Some(bytes) = committed_extent_data_bytes(state)? {
            return Ok(bytes);
        }
        content_allocation_entries_for_state_pool(self.store, state)
            .and_then(|entries| allocation_bytes(&entries))
    }
}

/// Recover committed logical DATA usage from the durable extent authority.
///
/// Content-object allocation grains are a physical protection input and can
/// be larger than the written range inside a sparse chunk. Once a transaction
/// carries extent maps, those exact DATA/PENDING_DATA lengths are the logical
/// counter floor used by mounted statfs. UNWRITTEN lengths remain represented
/// by the separate committed reserved-bytes counter.
fn committed_extent_data_bytes(state: &FileSystemState) -> Result<Option<u64>> {
    let extent_maps = state
        .extent_maps
        .lock()
        .map_err(|_| FileSystemError::CorruptState {
            reason: "recovered extent-map authority lock is poisoned",
        })?;
    if extent_maps.is_empty() {
        return Ok(None);
    }

    let mut data_bytes = 0_u64;
    for extent_map in extent_maps.values() {
        let entries =
            extent_map
                .lookup_range(0, u64::MAX)
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "recovered extent map could not provide capacity usage",
                })?;
        for entry in entries {
            if entry.is_data() || entry.is_pending_data() {
                data_bytes =
                    data_bytes
                        .checked_add(entry.length)
                        .ok_or(FileSystemError::SizeOverflow {
                            requested: u64::MAX,
                        })?;
            }
        }
    }
    Ok(Some(data_bytes))
}

/// Intent-log payload for a `copy_file_range` operation.
pub struct CopyFileRangeIntent {
    pub src_ino: InodeId,
    pub src_fh: u64,
    pub dst_ino: InodeId,
    pub dst_fh: u64,
    pub src_offset: u64,
    pub dst_offset: u64,
    pub len: u64,
}

impl PoolDatasetOwner {
    /// Get the shared poison notification handle for the dataset lifecycle.
    #[must_use]
    pub fn poison_notification(&self) -> PoisonNotification {
        self.filesystem.lifecycle.poison_notification()
    }

    /// Return this filesystem dataset's logical capacity projection.
    #[must_use]
    pub fn dataset_capacity(&self) -> &DatasetCapacityProjection {
        &self.filesystem.dataset_capacity
    }

    /// Test-only compatibility accessor for dataset logical accounting.
    #[cfg(test)]
    #[must_use]
    pub fn capacity_authority(&self) -> &DatasetCapacityProjection {
        self.dataset_capacity()
    }

    /// Set the dataset ID for the currently mounted filesystem.
    ///
    /// Used as the anchor for quota hierarchy ancestor-chain traversal
    /// during statfs derivation, ENOSPC gating, and cache-governor budget
    /// partition accounting.
    #[cfg(test)]
    pub fn set_mounted_dataset_id(&mut self, id: [u8; 16]) -> Result<()> {
        self.ensure_mutation_allowed("set mounted dataset identity")?;
        let dataset_changed = self.filesystem.mounted_dataset_id != id;
        self.filesystem.mounted_dataset_id = id;
        self.filesystem.state.set_inode_authority_dataset_id(id);
        if dataset_changed {
            let partition = self.cache_budget_partition();
            self.filesystem
                .inode_cache
                .borrow_mut()
                .set_budget_partition(partition);
        }
        Ok(())
    }

    /// Set the current placement epoch for send/receive stream attribution.
    /// Callers in the multi-node stack should set this before exporting.
    #[cfg(all(test, feature = "replication-io"))]
    pub(crate) fn set_placement_epoch(&mut self, epoch: u64) -> Result<()> {
        self.ensure_mutation_allowed("set mounted placement epoch")?;
        self.filesystem.placement_epoch = Some(epoch);
        Ok(())
    }

    // Every scoped handle addresses one stable dataset under the same Pool
    // lock. Never move a Pool runtime or leave an engine shared independently
    // of that lock. The cached selection costs nothing for a single mount.
    fn select_attached_filesystem(&mut self, dataset: [u8; 16]) {
        if self.mounted_dataset_id() == dataset {
            return;
        }
        let next = self
            .parked_filesystems
            .remove(&dataset)
            .expect("attached filesystem handle");
        let previous = std::mem::replace(&mut self.filesystem, next);
        self.parked_filesystems
            .insert(previous.mounted_dataset_id, previous);
    }

    /// Whether this stable dataset has an attached filesystem engine.
    pub fn filesystem_is_attached(&self, dataset: DatasetId) -> bool {
        self.filesystem.mounted_dataset_id == *dataset.as_bytes()
            || self.parked_filesystems.contains_key(dataset.as_bytes())
    }

    fn attach_filesystem_engine(
        &mut self,
        path: &str,
        read_only: bool,
        read_cache_budget: &tidefs_cache_core::Governor,
    ) -> Result<[u8; 16]> {
        self.ensure_mutation_allowed("attach local Pool filesystem")?;
        if self.store.pool().pending_device_removal_path()?.is_some()
            || self
                .store
                .pool()
                .has_device_replacement_predecessor_resume()
        {
            return Err(FileSystemError::Unsupported {
                operation: "attach local Pool filesystem",
                reason: "complete pending device recovery before adding a filesystem mount",
            });
        }
        let catalog = self.store.dataset_catalog();
        let dataset = catalog
            .mount_lookup(path)
            .map_err(tidefs_pool_runtime::PoolRuntimeError::from)?;
        if self.filesystem_is_attached(dataset) {
            return Err(FileSystemError::Unsupported {
                operation: "attach local Pool filesystem",
                reason: "the filesystem is already attached to this Pool owner",
            });
        }
        if catalog.dataset_type(path).ok() != Some(DatasetType::Filesystem)
            || catalog
                .lifecycle_state(path)
                .map(|state| state.to_u8())
                .ok()
                != Some(0)
        {
            return Err(FileSystemError::Unsupported {
                operation: "attach local Pool filesystem",
                reason: "the dataset is not an active filesystem",
            });
        }
        let recovery_policy = if read_only
            || !self.filesystem.recovery_policy.allows_any_mutation()
            || mounted_access_readonly_from_catalog(catalog, path)?
        {
            RecoveryPolicy::ReadOnly
        } else {
            self.filesystem.recovery_policy
        };
        let key = self.filesystem.root_authentication_key;
        let allocator_policy = self.filesystem.allocator_policy;
        let pool_path = self.store.pool().root_path().to_path_buf();
        let (state, _) = recovery::recover_canonical_committed_state_for_dataset(
            &mut self.store,
            dataset,
            key,
            recovery_policy,
        )?;
        let (engine, _, _) = Self::assemble_filesystem_engine(
            &mut self.store,
            &pool_path,
            path,
            dataset,
            state,
            allocator_policy,
            key,
            None,
            None,
            recovery_policy,
            false,
        )?;
        let id = *dataset.as_bytes();
        engine.inode_cache.borrow_mut().set_governor(read_cache_budget.clone(), id.into());
        self.parked_filesystems.insert(id, Box::new(engine));
        let previous = self.mounted_dataset_id();
        self.select_attached_filesystem(id);
        let result = self.finish_mounted_filesystem_open();
        self.select_attached_filesystem(previous);
        if result.is_err() {
            self.parked_filesystems.remove(&id);
        }
        result.map(|()| id)
    }

    /// Return the mounted dataset ID (defaults to root dataset).
    #[must_use]
    pub fn mounted_dataset_id(&self) -> [u8; 16] {
        self.filesystem.mounted_dataset_id
    }

    /// Exact catalog path selected for operations through this engine.
    pub fn mounted_dataset_path(&self) -> &str {
        &self.filesystem.mounted_dataset_path
    }

    /// Resolve whether the selected dataset's canonical property ancestry
    /// requires a read-only mounted owner.
    pub fn mounted_access_readonly(&self) -> Result<bool> {
        mounted_access_readonly_from_catalog(
            self.dataset_catalog(),
            &self.filesystem.mounted_dataset_path,
        )
    }

    fn refresh_mounted_space_quota_from_catalog(&mut self) -> Result<()> {
        let mounted_path = self.filesystem.mounted_dataset_path.clone();
        let quota_bytes = mounted_space_quota_from_catalog(self.dataset_catalog(), &mounted_path)?;
        self.filesystem
            .state
            .space_accounting
            .set_quota(quota_bytes.unwrap_or(0));
        let dataset_capacity = self.derive_dataset_capacity_counters();
        self.filesystem
            .dataset_capacity
            .refresh_committed_accounting(
                &self.filesystem.state.space_accounting,
                dataset_capacity,
            );
        Ok(())
    }

    fn object_keyspace(&self) -> FilesystemObjectKeyspace {
        FilesystemObjectKeyspace::new(DatasetId::from_bytes(self.filesystem.mounted_dataset_id))
    }

    fn mounted_content_reader(&self) -> MountedContentReadAuthority<'_> {
        MountedContentReadAuthority::for_dataset(
            self.store.pool(),
            DatasetId::from_bytes(self.filesystem.mounted_dataset_id),
        )
    }

    #[cfg(test)]
    fn cache_budget_partition(&self) -> tidefs_cache_core::BudgetPartitionKey {
        tidefs_cache_core::BudgetPartitionKey::from_bytes(self.filesystem.mounted_dataset_id)
    }

    /// Install a nested dataset quota hierarchy for multi-dataset quota
    /// enforcement.
    ///
    /// Once set, [`statfs`](Self::statfs) and ENOSPC gating consult ancestor
    /// quotas along the chain. The caller is responsible for configuring
    /// quota limits and building the parent map from the dataset catalog.
    #[cfg(test)]
    pub(crate) fn set_quota_hierarchy(&mut self, hierarchy: DatasetQuotaHierarchy) -> Result<()> {
        self.ensure_mutation_allowed("set mounted quota hierarchy")?;
        self.filesystem.quota_parent_map = self.build_quota_parent_map_from_catalog();
        self.filesystem.quota_hierarchy = Some(hierarchy);
        Ok(())
    }

    /// Look up the parent dataset ID for a given dataset ID.
    fn quota_parent_of(&self, id: &[u8; 16]) -> Option<[u8; 16]> {
        self.filesystem.quota_parent_map.get(id).copied()
    }

    /// Build the quota parent map from the pool-wide dataset catalog.
    ///
    /// Iterates all catalog entries, computes the parent dataset ID for
    /// each, and returns a map from child dataset ID to parent dataset ID.
    /// Root datasets (no parent) are excluded from the map keys.
    /// Call [`set_quota_parent_map`](Self::set_quota_parent_map) with the
    /// result after configuring the quota hierarchy.
    #[cfg(test)]
    fn build_quota_parent_map_from_catalog(&self) -> HashMap<[u8; 16], [u8; 16]> {
        let mut map = HashMap::new();
        let entries = self.dataset_catalog().entries();
        for (path, child_id) in &entries {
            if let Some((parent_path, _name)) = path.rsplit_once('/') {
                if let Ok(parent_id) = self.dataset_catalog().lookup(parent_path) {
                    map.insert(*child_id.as_bytes(), *parent_id.as_bytes());
                }
            }
        }
        map
    }

    /// Run a hierarchy-aware ENOSPC check for `requested_bytes`.
    ///
    /// Checks Pool physical admission, this filesystem dataset's logical
    /// projection, and (when configured) the nested dataset quota hierarchy.
    /// Returns `Ok(())` if every layer admits the write, or
    /// `Err(Errno::ENOSPC)` if any layer refuses.
    pub fn check_enospc_with_hierarchy(
        &self,
        requested_bytes: u64,
    ) -> std::result::Result<(), Errno> {
        self.check_physical_capacity(requested_bytes)?;
        // Dataset logical/quota projection is the second, independent limit.
        self.filesystem
            .dataset_capacity
            .check_enospc(requested_bytes)?;
        // Hierarchy check when configured.
        if let Some(ref hierarchy) = self.filesystem.quota_hierarchy {
            let pool_free = self.filesystem.dataset_capacity.free_bytes();
            let decision = hierarchy.check_delta(
                self.filesystem.mounted_dataset_id,
                requested_bytes,
                0,
                pool_free,
                |id| self.quota_parent_of(id),
            );
            if decision.is_refusal() {
                return Err(Errno::ENOSPC);
            }
        }
        Ok(())
    }

    /// Reserve bytes through the capacity authority with hierarchy-aware
    /// quota checks, returning a reservation handle that must be committed
    /// on success or dropped to auto-release.
    ///
    /// This replaces the former check-then-record pattern (check_enospc +
    /// record_allocation) with an atomic reservation lifecycle: the bytes
    /// are held in reserved state for the duration of the operation,
    /// preventing concurrent operations from claiming the same capacity.
    pub fn reserve_with_hierarchy(
        &self,
        requested_bytes: u64,
    ) -> Result<CapacityReservationHandle<'_>> {
        self.ensure_mutation_allowed("reserve filesystem capacity")?;
        // Fast path: zero-byte reservations are valid and inert.
        if requested_bytes == 0 {
            return self
                .dataset_capacity
                .reserve(0)
                .map_err(|_| self.capacity_reservation_error(0));
        }
        self.store
            .ensure_physical_capacity(requested_bytes)
            .map_err(|error| self.map_physical_capacity_error(error, requested_bytes))?;
        self.reserve_dataset_growth(requested_bytes)
    }

    fn reserve_dataset_growth(
        &self,
        requested_bytes: u64,
    ) -> Result<CapacityReservationHandle<'_>> {
        // Check the dataset logical/quota projection independently.
        self.filesystem
            .dataset_capacity
            .check_enospc(requested_bytes)
            .map_err(|_| self.capacity_reservation_error(requested_bytes))?;
        // Hierarchy check when configured.
        if let Some(ref hierarchy) = self.filesystem.quota_hierarchy {
            let pool_free = self.filesystem.dataset_capacity.free_bytes();
            let decision = hierarchy.check_delta(
                self.filesystem.mounted_dataset_id,
                requested_bytes,
                0,
                pool_free,
                |id| self.quota_parent_of(id),
            );
            if decision.is_refusal() {
                return Err(self.capacity_reservation_error(requested_bytes));
            }
        }
        // Atomically reserve the bytes: this moves them from free to reserved
        // so concurrent operations cannot also claim them.
        self.filesystem
            .dataset_capacity
            .reserve(requested_bytes)
            .map_err(|_| self.capacity_reservation_error(requested_bytes))
    }

    fn reserve_dataset_replacement(
        &self,
        requested_bytes: u64,
        replacement_credit_bytes: u64,
    ) -> Result<CapacityReservationHandle<'_>> {
        self.ensure_mutation_allowed("reserve replacement filesystem capacity")?;
        if requested_bytes == 0 {
            return self
                .dataset_capacity
                .reserve(0)
                .map_err(|_| self.capacity_reservation_error(0));
        }
        let net_new_bytes = requested_bytes.saturating_sub(replacement_credit_bytes);
        if let Some(ref hierarchy) = self.filesystem.quota_hierarchy {
            let pool_free = self.filesystem.dataset_capacity.free_bytes();
            let decision = hierarchy.check_delta(
                self.filesystem.mounted_dataset_id,
                net_new_bytes,
                0,
                pool_free,
                |id| self.quota_parent_of(id),
            );
            if decision.is_refusal() {
                return Err(self.capacity_reservation_error(requested_bytes));
            }
        }
        self.filesystem
            .dataset_capacity
            .reserve_with_replacement_credit(requested_bytes, replacement_credit_bytes)
            .map_err(|_| self.capacity_reservation_error(requested_bytes))
    }

    fn capacity_reservation_error(&self, requested: u64) -> FileSystemError {
        let dataset_available = self.filesystem.dataset_capacity.available_bytes();
        let dataset_capacity = self.filesystem.dataset_capacity.total_bytes();
        let (available, capacity) = self
            .store
            .physical_capacity()
            .map(|physical| {
                (
                    dataset_available.min(physical.available_bytes),
                    dataset_capacity.min(physical.total_bytes),
                )
            })
            .unwrap_or((0, dataset_capacity));
        FileSystemError::NoSpace {
            resource: LocalStorageResource::ContentBytes,
            requested,
            available,
            capacity,
            allocated: self.filesystem.dataset_capacity.used_bytes(),
        }
    }

    fn map_physical_capacity_error(
        &self,
        error: PoolRuntimeError,
        requested: u64,
    ) -> FileSystemError {
        match error {
            PoolRuntimeError::PhysicalNoSpace { .. } => self.capacity_reservation_error(requested),
            other => FileSystemError::from(other),
        }
    }

    fn check_physical_capacity(&self, requested_bytes: u64) -> std::result::Result<(), Errno> {
        self.store
            .ensure_physical_capacity(requested_bytes)
            .map_err(|error| match error {
                PoolRuntimeError::PhysicalNoSpace { .. } => Errno::ENOSPC,
                _ => Errno::EIO,
            })
    }

    /// Compute the effective capacity ceiling for the mounted dataset,
    /// considering the quota hierarchy (if configured) and current pool
    /// capacity.
    ///
    /// Returns the most restrictive limit along the ancestor chain,
    /// or the pool physical capacity when no hierarchy is set.
    #[must_use]
    fn effective_capacity_bytes(&self, pool_capacity_bytes: u64) -> u64 {
        if let Some(ref hierarchy) = self.filesystem.quota_hierarchy {
            hierarchy.effective_capacity(
                self.filesystem.mounted_dataset_id,
                pool_capacity_bytes,
                |id| self.quota_parent_of(id),
            )
        } else {
            pool_capacity_bytes
        }
    }

    pub(crate) fn clamp_statfs_blocks(
        &self,
        cs: CapacityStatfs,
        pool_capacity_bytes: u64,
        free_blocks_limit: u64,
        avail_blocks_limit: u64,
    ) -> (u64, u64, u64) {
        let ceiling_blocks = if cs.block_size == 0 {
            0
        } else {
            self.effective_capacity_bytes(pool_capacity_bytes)
                .saturating_div(u64::from(cs.block_size))
        };
        let total_blocks = cs.total_blocks.min(ceiling_blocks);
        let free_blocks = cs.free_blocks.min(free_blocks_limit).min(total_blocks);
        let avail_blocks = cs.avail_blocks.min(avail_blocks_limit).min(free_blocks);
        (total_blocks, free_blocks, avail_blocks)
    }

    /// Attach a deferred cleanup engine for post-commit orphan drain
    /// and block reclamation.
    #[cfg(feature = "data-policy")]
    pub fn with_cleanup_engine(
        mut self,
        engine: CleanupEngine<Box<dyn JobExecutor + Send>>,
    ) -> Result<Self> {
        self.ensure_mutation_allowed("attach deferred cleanup engine")?;
        self.filesystem.cleanup_engine = Some(engine);
        Ok(self)
    }

    /// Get a shared reference to the dataset lifecycle.
    ///
    /// Callers that need to drive lifecycle transitions (e.g. destroy,
    /// abort-and-heal, tombstone reaping) use the mutable accessor below.
    #[must_use]
    pub fn lifecycle(&self) -> &DatasetLifecycle {
        &self.filesystem.lifecycle
    }

    /// Get an exclusive reference to the dataset lifecycle for driving
    /// state transitions.
    ///
    /// Callers must ensure that no concurrent filesystem operation races
    /// against the lifecycle transition. In practice, the lifecycle is
    /// only driven through the admin control-plane while the filesystem
    /// is quiesced or during single-threaded mount/unmount sequences.
    pub fn lifecycle_mut(&mut self) -> Result<&mut DatasetLifecycle> {
        self.ensure_mutation_allowed("mutate dataset lifecycle")?;
        Ok(&mut self.filesystem.lifecycle)
    }

    /// Get a shared reference to the durable dataset catalog.
    ///
    /// This is the canonical pool-wide B+tree mapping hierarchical dataset
    /// paths to stable [`DatasetId`] values. It supports
    /// [`DatasetCatalog::mount_lookup`] for mount/import path resolution
    /// and [`DatasetCatalog::rename`] for online renames without unmount.
    #[must_use]
    pub fn dataset_catalog(&self) -> &DatasetCatalog {
        self.store.dataset_catalog()
    }

    /// Get an exclusive reference to the durable dataset catalog for
    /// driving catalog mutations (create, destroy, rename, lifecycle
    /// transitions).
    ///
    /// Callers must ensure that no concurrent catalog lookups race
    /// against the mutation. In practice, catalog mutations are only
    /// driven through the admin control-plane while the filesystem is
    /// quiesced or during single-threaded mount/unmount sequences.
    pub fn dataset_catalog_mut(&mut self) -> Result<&mut DatasetCatalog> {
        self.ensure_mutation_allowed("mutate dataset catalog")?;
        Ok(self.store.dataset_catalog_mut()?)
    }

    /// Publish staged catalog changes through the canonical Pool root.
    ///
    /// Callers that mutate the catalog via [`dataset_catalog_mut`] must
    /// call this before returning to ensure crash recovery can reload
    /// the catalog state.
    pub fn persist_dataset_catalog(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("persist dataset catalog")?;
        let current_root = self.selected_committed_root_summary()?;
        let transaction_id =
            next_mounted_commit_transaction_id(self.filesystem.state.generation, &current_root)?;
        persist_state_with_runtime_at_vacant_successor(
            &mut self.store,
            &self.filesystem.state,
            transaction_id,
            self.filesystem.root_authentication_key,
        )?;
        Ok(())
    }

    /// Create one named Pool-backed volume without manufacturing filesystem
    /// state for it. The mounted process remains the sole Pool owner while
    /// the neutral runtime publishes the catalog entry and typed volume root.
    pub fn create_volume_dataset(
        &mut self,
        path: &str,
        dataset_id: DatasetId,
        capacity_bytes: u64,
        properties: Vec<u8>,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
    ) -> Result<tidefs_pool_runtime::VolumeGeometry> {
        self.ensure_mutation_allowed("create Pool volume")?;
        let result = self.store.create_volume(
            path,
            dataset_id,
            capacity_bytes,
            properties,
            flags,
            sync_guarantee,
        );
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Atomically create one independently rooted filesystem while this
    /// mounted process remains the sole owner of the Pool runtime.
    pub fn create_filesystem_dataset(
        &mut self,
        path: &str,
        dataset_id: DatasetId,
        properties: Vec<u8>,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
    ) -> Result<tidefs_pool_runtime::DatasetRootRef> {
        self.ensure_mutation_allowed("create Pool filesystem")?;
        let result = create_filesystem_dataset_in_pool_runtime(
            &mut self.store,
            path,
            dataset_id,
            properties,
            flags,
            sync_guarantee,
            self.filesystem.root_authentication_key,
        );
        if self.store.publication_requires_reopen() {
            self.arm_mutation_reopen_fence();
        }
        result
    }

    /// Atomically remove one unmounted filesystem's catalog entry and typed
    /// root while this process remains the sole Pool owner.
    pub fn destroy_filesystem_dataset(&mut self, path: &str) -> Result<DatasetId> {
        self.ensure_mutation_allowed("destroy Pool filesystem")?;
        let target_id = self
            .store
            .dataset_catalog()
            .lookup(path)
            .map_err(tidefs_pool_runtime::PoolRuntimeError::from)?;
        if self.filesystem_is_attached(target_id) {
            return Err(FileSystemError::Unsupported {
                operation: "destroy mounted Pool filesystem",
                reason: "unmount the target filesystem before destroying it",
            });
        }
        let result = self.store.destroy_filesystem(path);
        if self.store.publication_requires_reopen() {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Commit exact geometry for one named Pool-backed volume.
    pub fn resize_volume_dataset(
        &mut self,
        path: &str,
        capacity_bytes: u64,
    ) -> Result<tidefs_pool_runtime::VolumeResizeResult> {
        self.ensure_mutation_allowed("resize Pool volume")?;
        let result = self.store.resize_volume(path, capacity_bytes);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Atomically rename one canonical Pool dataset and its direct snapshots.
    pub fn rename_pool_dataset(&mut self, old_path: &str, new_path: &str) -> Result<DatasetId> {
        self.ensure_mutation_allowed("rename Pool dataset")?;
        if std::iter::once(self.filesystem.as_ref())
            .chain(self.parked_filesystems.values().map(Box::as_ref))
            .any(|engine| {
                let path = engine.mounted_dataset_path.as_str();
                path == old_path
                    || path
                        .strip_prefix(old_path)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            })
        {
            return Err(FileSystemError::Unsupported {
                operation: "rename Pool dataset",
                reason: "unmount the target filesystem and its children before renaming",
            });
        }
        let result = self.store.rename_dataset(old_path, new_path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Atomically publish one canonical snapshot of a committed Pool volume.
    pub fn create_volume_snapshot_dataset(
        &mut self,
        path: &str,
    ) -> Result<tidefs_pool_runtime::VolumeSnapshotSummary> {
        self.ensure_mutation_allowed("create Pool volume snapshot")?;
        let result = self.store.create_volume_snapshot(path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Return checksum-validated canonical Pool volume snapshots.
    pub fn list_volume_snapshot_datasets(
        &self,
    ) -> Result<Vec<tidefs_pool_runtime::VolumeSnapshotSummary>> {
        self.store
            .list_volume_snapshots()
            .map_err(FileSystemError::from)
    }

    /// Restore a Pool volume from an exact snapshot root while retaining it.
    pub fn restore_volume_snapshot_dataset(
        &mut self,
        path: &str,
    ) -> Result<tidefs_pool_runtime::VolumeSnapshotRestoreResult> {
        self.ensure_mutation_allowed("restore Pool volume snapshot")?;
        let result = self.store.restore_volume_snapshot(path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Logically destroy one canonical Pool volume snapshot.
    pub fn destroy_volume_snapshot_dataset(
        &mut self,
        path: &str,
    ) -> Result<tidefs_pool_runtime::VolumeSnapshotDestroyResult> {
        self.ensure_mutation_allowed("destroy Pool volume snapshot")?;
        let result = self.store.destroy_volume_snapshot(path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Atomically create one writable Pool volume clone from a canonical
    /// volume snapshot.
    pub fn create_volume_clone_dataset(
        &mut self,
        clone_path: &str,
        snapshot_path: &str,
    ) -> Result<tidefs_pool_runtime::VolumeCloneSummary> {
        self.ensure_mutation_allowed("create Pool volume clone")?;
        let result = self.store.create_volume_clone(clone_path, snapshot_path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Atomically sever one Pool volume clone's snapshot lineage while
    /// retaining its writable dataset and bytes.
    pub fn promote_volume_clone_dataset(
        &mut self,
        path: &str,
    ) -> Result<tidefs_pool_runtime::VolumeCloneSummary> {
        self.ensure_mutation_allowed("promote Pool volume clone")?;
        let result = self.store.promote_volume_clone(path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Atomically remove one unpromoted Pool volume clone's catalog and root.
    pub fn destroy_volume_clone_dataset(
        &mut self,
        path: &str,
    ) -> Result<tidefs_pool_runtime::VolumeCloneDestroyResult> {
        self.ensure_mutation_allowed("destroy Pool volume clone")?;
        let result = self.store.destroy_volume_clone(path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Atomically remove one named Pool-backed volume's catalog entry and
    /// typed root, then hand released immutable objects to Pool deletion.
    pub fn destroy_volume_dataset(
        &mut self,
        path: &str,
    ) -> Result<tidefs_pool_runtime::VolumeDestroyResult> {
        self.ensure_mutation_allowed("destroy Pool volume")?;
        let result = self.store.destroy_volume(path);
        if matches!(
            &result,
            Err(tidefs_pool_runtime::PoolRuntimeError::PublicationOutcomeUncertain(_))
        ) {
            self.arm_mutation_reopen_fence();
        }
        result.map_err(FileSystemError::from)
    }

    /// Borrow the one neutral runtime owned beside the mounted filesystem
    /// engine. Read-only carriers use this without reopening Pool devices.
    #[must_use]
    pub fn pool_runtime(&self) -> &PoolRuntime {
        &self.store
    }

    /// Borrow the one neutral runtime for a fenced mutation. This keeps the
    /// mounted reopen fence authoritative for non-filesystem carriers while
    /// avoiding a filesystem-shaped forwarding path.
    pub fn pool_runtime_mut(&mut self, operation: &'static str) -> Result<&mut PoolRuntime> {
        self.ensure_mutation_allowed(operation)?;
        Ok(&mut self.store)
    }

    /// Open one committed named volume through the neutral Pool owner.
    pub fn open_pool_volume(&self, path: &str) -> Result<tidefs_pool_runtime::PoolVolume> {
        Ok(self.store.open_volume(path)?)
    }

    /// Read committed or handle-private blocks through the mounted Pool owner.
    pub fn read_pool_volume_blocks(
        &self,
        volume: &tidefs_pool_runtime::PoolVolume,
        start_block: u64,
        block_count: u64,
    ) -> Result<Vec<u8>> {
        Ok(volume.read_blocks(&self.store, start_block, block_count)?)
    }

    /// Stage whole-block writes through the mounted Pool owner.
    pub fn write_pool_volume_blocks(
        &self,
        volume: &mut tidefs_pool_runtime::PoolVolume,
        start_block: u64,
        payload: &[u8],
    ) -> Result<()> {
        Ok(volume.write_blocks(&self.store, start_block, payload)?)
    }

    /// Stage discard/write-zeroes through the mounted Pool owner.
    pub fn zero_pool_volume_blocks(
        &self,
        volume: &mut tidefs_pool_runtime::PoolVolume,
        start_block: u64,
        block_count: u64,
    ) -> Result<()> {
        Ok(volume.zero_blocks(&self.store, start_block, block_count)?)
    }

    /// Publish a volume's dirty copy-on-write map through the same canonical
    /// Pool root used by mounted filesystem durability.
    pub fn flush_pool_volume(
        &mut self,
        volume: &mut tidefs_pool_runtime::PoolVolume,
    ) -> Result<()> {
        self.ensure_mutation_allowed("flush Pool volume")?;
        Ok(volume.flush(&mut self.store)?)
    }

    /// Get a shared reference to the durable pool properties.
    #[must_use]
    pub fn pool_properties(&self) -> &PropertySet {
        self.store.pool_properties()
    }

    /// Return durable Pool-member presence and identity from the mounted Pool
    /// authority without exposing raw stores or label bytes to a live owner.
    #[must_use]
    pub fn pool_topology_status(&self) -> tidefs_local_object_store::pool::PoolTopologyStatus {
        self.store.pool().topology_status()
    }

    /// Get an exclusive reference to the durable pool properties for mutation.
    pub fn pool_properties_mut(&mut self) -> Result<&mut PropertySet> {
        self.ensure_mutation_allowed("mutate pool properties")?;
        Ok(self.store.pool_properties_mut()?)
    }

    /// Configure only this node's mounted write workers; never changes media.
    pub fn configure_write_workers(&mut self, node_limit: Option<u8>) {
        self.write_chunk_workers.set_node_limit(node_limit);
        self.apply_write_worker_policy();
    }

    /// Set this mounted owner's local ceiling without changing media.
    pub fn configure_parity_workers(&mut self, node_limit: Option<u8>) {
        self.store.pool_mut().set_parity_worker_node_cap(node_limit);
    }

    fn apply_write_worker_policy(&mut self) {
        use tidefs_dataset_properties::{
            PropertyKey, PropertyValue, DEFAULT_WRITE_WORKERS, WRITE_WORKERS_PROPERTY,
        };
        let key = PropertyKey::new(WRITE_WORKERS_PROPERTY);
        let limit = match self.pool_properties().get(&key).map(|entry| &entry.value) {
            Some(PropertyValue::U64(limit)) => *limit,
            None => u64::from(DEFAULT_WRITE_WORKERS),
            // A malformed persisted value cannot raise the execution budget.
            _ => 0,
        };
        self.write_chunk_workers.set_pool_limit(limit);
    }

    /// Persist the pool properties to the pool store after mutation.
    pub fn persist_pool_properties(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("persist pool properties")?;
        #[cfg(not(feature = "data-policy"))]
        if properties_select_compression(self.pool_properties()) {
            return Err(FileSystemError::Unsupported {
                operation: "persist mounted compression policy",
                reason: "compression properties require the data-policy feature",
            });
        }
        self.store.publish_metadata()?;
        self.apply_write_worker_policy();
        Ok(())
    }

    /// Persist the dataset feature flags to the pool store after mutation.
    ///
    /// Callers that mutate feature flags via [`feature_flags_mut`] must call
    /// this before returning to ensure crash recovery can reload the feature
    /// flag state. This writes the per-class B-trees and the roots pointer
    /// object in a single durable batch.
    pub fn persist_feature_flags(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("persist dataset feature flags")?;
        #[cfg(not(feature = "data-policy"))]
        if feature_flags_select_data_policy(&self.filesystem.feature_flags) {
            return Err(FileSystemError::Unsupported {
                operation: "persist mounted data-policy feature flags",
                reason: "compression and dedup feature flags require the data-policy feature",
            });
        }
        // Write per-class feature B-trees into the pool store.
        let roots = self
            .filesystem
            .feature_flags
            .persist_for_dataset(self.store.pool_mut(), self.filesystem.mounted_dataset_id)?;
        // Write the roots pointer object so remount can locate the B-trees.
        let buf = roots.encode();
        let feature_flags_roots_key = self.object_keyspace().feature_flags_roots();
        self.store
            .pool_mut()
            .put(DeviceIoClass::Data, feature_flags_roots_key, &buf)?;
        self.store.pool_mut().sync_all()?;
        Ok(())
    }

    /// Refresh runtime policies (`content_compression_policy`,
    /// `dedup_enabled`) from the current feature flags.
    ///
    /// Callers that mutate feature flags via [`feature_flags_mut`] on a
    /// live (already-mounted) filesystem should call this after
    /// [`persist_feature_flags`] so that new writes use the updated
    #[cfg(feature = "data-policy")]
    pub fn refresh_policies_from_features(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("refresh mounted feature policies")?;
        // Try dataset-property-based compression first, then feature flags.
        let (policy, source) = self.resolve_effective_compression_policy()?;
        self.filesystem.content_compression_policy = policy;
        self.filesystem.compression_policy_source = source;
        self.filesystem.state.content_compression_policy =
            self.filesystem.content_compression_policy.clone();
        // Dedup policy.
        if let Some(dedup_name) =
            tidefs_types_dataset_feature_flags_core::FeatureName::from_str("org.tidefs:dedup")
        {
            self.filesystem.dedup_enabled = self.filesystem.feature_flags.is_enabled(&dedup_name);
        }
        Ok(())
    }

    /// Resolve the effective compression policy, preferring dataset properties
    /// over feature flags and returning the source of the resolution.
    #[cfg(feature = "data-policy")]
    fn resolve_effective_compression_policy(
        &self,
    ) -> Result<(ContentCompressionPolicy, CompressionPolicySource)> {
        // Check pool properties first (pool-scoped compression override).
        if let Some((policy, source)) =
            resolve_compression_policy_from_properties(self.pool_properties())?
        {
            return Ok((policy, source));
        }
        // Fall back to feature flags.
        let policy = resolve_compression_policy(&self.filesystem.feature_flags);
        let source = if policy.algorithm == ContentCompressionAlgorithm::None {
            CompressionPolicySource::Default
        } else {
            CompressionPolicySource::FeatureFlag
        };
        Ok((policy, source))
    }

    /// Return the effective content compression policy and its resolution source.
    ///
    /// This is the observability surface: operators can inspect which
    /// compression algorithm is currently active and whether it was set
    /// via a typed property, feature flag, or the default.
    #[must_use]
    #[cfg(feature = "data-policy")]
    pub fn effective_compression_policy_report(&self) -> EffectiveCompressionPolicyReport {
        self.filesystem
            .content_compression_policy
            .report(self.filesystem.compression_policy_source)
    }

    /// Get a shared reference to the dataset feature flags.
    #[must_use]
    pub fn feature_flags(&self) -> &FeatureFlags {
        &self.filesystem.feature_flags
    }

    /// Get an exclusive reference to the dataset feature flags.
    ///
    /// Callers must ensure that no concurrent filesystem operation races
    /// against a feature flag mutation. In practice, features are only
    /// enabled/disabled through the admin control-plane while the
    /// filesystem is quiesced or during mount-time gating.
    pub fn feature_flags_mut(&mut self) -> Result<&mut FeatureFlags> {
        self.ensure_mutation_allowed("mutate dataset feature flags")?;
        Ok(&mut self.filesystem.feature_flags)
    }

    /// Whether content-addressed chunk dedup is active for this filesystem.
    #[cfg(feature = "data-policy")]
    pub fn is_dedup_enabled(&self) -> bool {
        self.filesystem.dedup_enabled
    }

    /// Enable or disable content-addressed chunk dedup.
    #[cfg(feature = "data-policy")]
    pub fn set_dedup_enabled(&mut self, enabled: bool) -> Result<()> {
        self.ensure_mutation_allowed("set mounted dedup policy")?;
        self.filesystem.dedup_enabled = enabled;
        Ok(())
    }

    /// Return a snapshot of the current session dedup statistics.
    #[cfg(feature = "data-policy")]
    pub fn dedup_stats(&self) -> crate::dedup::DedupStats {
        self.filesystem.dedup_index.borrow().stats()
    }

    #[cfg(test)]
    pub(crate) fn writeback_range_tracker(
        &self,
    ) -> &Arc<Mutex<crate::dirty_page_tracker::DirtyPageTracker>> {
        &self.filesystem.writeback_range_tracker
    }

    /// Clone the mounted writeback-range tracker for the POSIX adapter.
    ///
    /// If root publication later becomes uncertain, the mounted filesystem
    /// replaces its tracker before returning the error. Any clone acquired
    /// here is then detached from live mounted state.
    pub fn clone_writeback_range_tracker(
        &self,
    ) -> Result<Arc<Mutex<crate::dirty_page_tracker::DirtyPageTracker>>> {
        self.ensure_mutation_allowed("access mounted writeback range tracker")?;
        Ok(Arc::clone(&self.filesystem.writeback_range_tracker))
    }

    /// Check whether a data write of `byte_count` bytes is admitted by
    /// the pool free-space watermark. Returns `Ok(())` when space is
    /// available, `Err(StoreError::NoSpace)` when the write would breach
    /// the low-watermark threshold.
    pub fn check_write_admission(&self, byte_count: u64) -> std::result::Result<(), StoreError> {
        self.store
            .pool()
            .check_write_admission(tidefs_local_object_store::DeviceIoClass::Data, byte_count)
    }

    /// Set the pool free-space low-watermark threshold in bytes.
    /// Data writes that would reduce available capacity below this
    /// threshold are refused with `ENOSPC`.  Set to 0 to disable.
    pub(crate) fn set_low_watermark_bytes(&mut self, bytes: u64) -> Result<()> {
        self.ensure_mutation_allowed("set mounted write-admission watermark")?;
        self.store.pool_mut().set_low_watermark_bytes(bytes);
        Ok(())
    }

    // ── POSIX advisory lock operations ──────────────────────────────────

    /// Return the committed local mount/session identity used for advisory locks.
    #[must_use]
    pub fn dataset_mount_id(&self) -> u64 {
        self.filesystem.dataset_mount_id
    }

    /// Query whether a conflicting lock exists on an inode for a given range.
    ///
    /// Returns `Some(LockConflict)` if a conflicting lock is held by another
    /// process, or `None` if the range is free.
    #[must_use]
    pub fn getlk(&self, inode: InodeId, requested: LockRange) -> Option<LockConflict> {
        self.filesystem.lock_tracker.borrow().query_conflict(
            self.filesystem.dataset_mount_id,
            inode.get(),
            requested,
        )
    }

    /// Acquire or release a byte-range advisory lock on an inode.
    ///
    /// On conflict (non-blocking mode), returns
    /// [`FileSystemError::AdvisoryLockConflict`] with the existing lock that
    /// caused the conflict. The caller should map this to `EAGAIN`.
    pub fn setlk(&self, inode: InodeId, requested: LockRange) -> Result<()> {
        if requested.lock_type != LockType::Unlock {
            self.ensure_mutation_allowed("acquire mounted advisory lock")?;
        }
        self.filesystem
            .lock_tracker
            .borrow_mut()
            .acquire(self.filesystem.dataset_mount_id, inode.get(), requested)
            .map_err(|conflict| FileSystemError::AdvisoryLockConflict { conflict })
    }

    /// Release all locks held by a given process across all inodes.
    ///
    /// Called on fd close or process exit to clean up held locks.
    pub fn release_locks_by_pid(&self, pid: u32) {
        self.filesystem
            .lock_tracker
            .borrow_mut()
            .release_by_pid(self.filesystem.dataset_mount_id, pid);
    }

    /// Release every advisory lock scoped to this local mount/session.
    pub fn release_all_locks_for_mount(&self) -> usize {
        self.filesystem
            .lock_tracker
            .borrow_mut()
            .release_all_for_mount(self.filesystem.dataset_mount_id)
    }

    /// Get the number of inodes with active locks.
    #[must_use]
    pub fn lock_inode_count(&self) -> usize {
        self.filesystem.lock_tracker.borrow().inode_count()
    }

    /// Wait for a byte-range lock to become available (`F_SETLKW`).
    ///
    /// Polls the lock tracker every ~10 ms, dropping the borrow between
    /// attempts. Returns `Ok(())` when acquired or
    /// [`FileSystemError::AdvisoryLockConflict`] if the timeout expires while
    /// a conflict persists.
    ///
    /// Pass `None` for `timeout` to wait indefinitely.
    pub fn lock_wait_acquire(
        &self,
        inode: InodeId,
        requested: LockRange,
        timeout: Option<Duration>,
    ) -> Result<()> {
        let deadline = timeout.map(|d| Instant::now() + d);
        let poll_interval = Duration::from_millis(10);
        loop {
            if requested.lock_type != LockType::Unlock {
                self.ensure_mutation_allowed("wait for mounted advisory lock")?;
            }
            let result = {
                let mut tracker = self.filesystem.lock_tracker.borrow_mut();
                tracker.acquire(self.filesystem.dataset_mount_id, inode.get(), requested)
            };
            match result {
                Ok(()) => return Ok(()),
                Err(conflict) => {
                    if let Some(deadline) = deadline {
                        if Instant::now() >= deadline {
                            return Err(FileSystemError::AdvisoryLockConflict { conflict });
                        }
                    }
                }
            }
            std::thread::sleep(poll_interval);
        }
    }
}

// Magic bytes for space counters binary encoding.
// Stored as a 4-byte sentinel to detect corruption and version mismatches.
/// Encode DatasetSpaceCountersV1 to a binary blob (magic + 8×u64 LE).
///
/// New fields appended at end for backward compatibility with 6-field records.
pub(crate) fn encode_space_counters(counters: &DatasetSpaceCountersV1) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + 8 * 8);
    out.extend_from_slice(&SPACE_COUNTERS_MAGIC_BYTES);
    out.extend_from_slice(&counters.logical_used_bytes.to_le_bytes());
    out.extend_from_slice(&counters.pinned_snapshot_bytes.to_le_bytes());
    out.extend_from_slice(&counters.reserved_bytes.to_le_bytes());
    out.extend_from_slice(&counters.orphan_bytes.to_le_bytes());
    out.extend_from_slice(&counters.quota_bytes.to_le_bytes());
    out.extend_from_slice(&counters.slop_bytes.to_le_bytes());
    out.extend_from_slice(&counters.physical_used_bytes.to_le_bytes());
    out.extend_from_slice(&counters.quota_soft_limit.to_le_bytes());
    out
}

/// Decode DatasetSpaceCountersV1 from a binary blob.
///
/// Accepts V1 (6-field, 56-byte) and V2 (8-field, 72-byte) formats.
/// New fields default to 0 for older records.
pub(crate) fn decode_space_counters(bytes: &[u8]) -> Result<DatasetSpaceCountersV1> {
    let min_len = 8 + 6 * 8;
    let full_len = 8 + 8 * 8;
    if bytes.len() < min_len {
        return Err(FileSystemError::Decode {
            object: "space counters",
            reason: "too short",
        });
    }
    if bytes.len() < 8 || bytes[..8] != SPACE_COUNTERS_MAGIC_BYTES {
        return Err(FileSystemError::Decode {
            object: "space counters",
            reason: "magic bytes do not match",
        });
    }
    let read_u64 = |offset: usize| -> u64 {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&bytes[offset..offset + 8]);
        u64::from_le_bytes(buf)
    };
    let physical_used_bytes = if bytes.len() >= 8 + 7 * 8 {
        read_u64(56)
    } else {
        0
    };
    let quota_soft_limit = if bytes.len() >= full_len {
        read_u64(64)
    } else {
        0
    };
    Ok(DatasetSpaceCountersV1 {
        logical_used_bytes: read_u64(8),
        pinned_snapshot_bytes: read_u64(16),
        reserved_bytes: read_u64(24),
        orphan_bytes: read_u64(32),
        quota_bytes: read_u64(40),
        slop_bytes: read_u64(48),
        physical_used_bytes,
        quota_soft_limit,
    })
}

/// Derive a stable filesystem identifier from the root path.
///
/// Uses a hash of the canonical path to produce a deterministic u64
/// that is stable across mounts of the same pool.
fn pool_uuid_from_path(root: &std::path::Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    root.hash(&mut hasher);
    hasher.finish()
}

fn allocate_local_dataset_mount_id(pool_uuid: u64) -> u64 {
    let sequence = NEXT_LOCAL_DATASET_MOUNT_ID.fetch_add(1, Ordering::Relaxed);
    let mut hasher = DefaultHasher::new();
    pool_uuid.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    sequence.hash(&mut hasher);
    match hasher.finish() {
        0 => sequence.max(1),
        id => id,
    }
}

impl PoolDatasetOwner {
    /// Stop the background scheduler runtime on unmount to avoid leaking threads.
    fn stop_background_scheduler(&mut self) {
        if let Some(ref mut runtime) = self.filesystem.background_scheduler {
            runtime.stop();
        }
        self.filesystem.background_scheduler = None;
    }

    /// Return the current durable Pool membership paths owned by this runtime.
    ///
    /// Mounted topology operations can replace or remove the paths supplied at
    /// import.  Clean shutdown must export these successor members rather than
    /// replaying the import owner's stale predecessor path list.
    #[must_use]
    pub fn current_pool_device_paths(&self) -> Vec<std::path::PathBuf> {
        self.store
            .pool()
            .config()
            .devices
            .iter()
            .map(|device| device.path.clone())
            .collect()
    }

    /// Complete the fallible storage side of a clean mounted shutdown.
    ///
    /// The mounted carrier calls this after it has stopped admitting work and
    /// joined the FUSE session, but before it exports Pool labels.  A successful
    /// close commits and syncs pending writable state, or only syncs the devices
    /// when the mounted owner is already mutation-quiescent. It then fences this
    /// in-process owner so neither a stale carrier handle nor [`Drop`] can publish
    /// after export.
    /// On failure the same fence forces recovery through a fresh reopen instead
    /// of giving the destructor an unreportable second publication attempt.
    pub fn close_mounted(&mut self) -> Result<()> {
        self.close_selected_filesystem(self.idle_reclaim)
    }

    fn close_selected_filesystem(&mut self, drain_idle_reclaim: bool) -> Result<()> {
        let _released_locks = self.release_all_locks_for_mount();
        self.stop_background_scheduler();

        let result = (|| {
            if let Some(error) = self.filesystem.idle_reclaim_error.take() {
                return Err(error);
            }
            if !self.filesystem.recovery_policy.allows_any_mutation() {
                return Ok(());
            }
            if self.mounted_mutation_quiescence_failure().is_none() {
                if !self.store.pool().has_data_placement_width()? {
                    return self.sync_retaining_reclaim_queue();
                }
                self.store.pool_mut().sync_all()?;
            } else {
                self.fsync_all()?;
            }
            if drain_idle_reclaim {
                self.drain_local_reclaim_queue_into_store()?;
            }
            Ok(())
        })();
        self.arm_mutation_reopen_fence();
        result
    }

    /// Quarantine this mounted instance after an indeterminate final-root
    /// publication.
    ///
    /// Set the refusal state before revoking shared mutable runtime handles.
    /// Joining the scheduler waits for any in-flight orphan/defrag/scrub cycle,
    /// so no background mutation survives the transition. Replacing the
    /// writeback tracker detaches every clone previously handed to the POSIX
    /// adapter from the live mounted state.
    fn arm_mutation_reopen_fence(&mut self) {
        self.filesystem.mutation_requires_reopen = true;
        self.filesystem.replicated_repair_retry_only = false;
        self.filesystem.writeback_range_tracker = Arc::new(Mutex::new(
            crate::dirty_page_tracker::DirtyPageTracker::new(),
        ));
        self.stop_background_scheduler();
    }

    /// Create the development default pool from a hidden regular-file device image.
    pub fn default_development_pool(
        root: &std::path::Path,
        options: &StoreOptions,
        encryption: Option<EncryptionConfig>,
        compression: Option<CompressionConfig>,
    ) -> Result<Pool> {
        Self::default_development_pool_with_min_image_bytes(
            root,
            options,
            encryption,
            compression,
            DEFAULT_LOCAL_FILESYSTEM_DEVELOPMENT_DEVICE_IMAGE_BYTES,
            RecoveryPolicy::default(),
        )
    }

    fn default_development_pool_with_min_image_bytes(
        root: &std::path::Path,
        options: &StoreOptions,
        encryption: Option<EncryptionConfig>,
        compression: Option<CompressionConfig>,
        min_image_bytes: u64,
        recovery_policy: RecoveryPolicy,
    ) -> Result<Pool> {
        let device_path = if recovery_policy.allows_any_mutation() {
            Self::ensure_default_development_device_image_with_min_bytes(root, min_image_bytes)?
        } else {
            Self::default_development_device_path(root)
        };
        let devices = [device_path];
        Self::block_device_pool_with_recovery_policy(
            root,
            &devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            encryption,
            compression,
            options,
            recovery_policy,
        )
    }

    fn hidden_regular_file_dev_image_bytes_for_content_capacity(
        content_capacity_bytes: u64,
    ) -> Result<u64> {
        let chunk_size = u64::from(content_chunk_size());
        let content_chunk_count = content_capacity_bytes
            .checked_add(chunk_size.saturating_sub(1))
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?
            / chunk_size;
        let record_overhead_bytes = content_chunk_count
            .checked_mul(RECORD_OVERHEAD_BYTES)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let pool_label_bytes = (tidefs_types_pool_label_core::POOL_LABEL_SIZE as u64)
            .checked_mul(2)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let churn_slack_bytes = (content_capacity_bytes / DEVELOPMENT_DEVICE_CHURN_SLACK_DIVISOR)
            .max(DEFAULT_MAX_SEGMENT_BYTES);

        let mut total = content_capacity_bytes;
        for component in [pool_label_bytes, record_overhead_bytes, churn_slack_bytes] {
            total = total
                .checked_add(component)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
        }
        Ok(total)
    }

    #[must_use]
    pub fn default_development_device_path(root: impl AsRef<Path>) -> std::path::PathBuf {
        root.as_ref()
            .join(DEFAULT_DEVELOPMENT_DEVICE_DIR)
            .join(DEFAULT_DEVELOPMENT_DEVICE_IMAGE)
    }

    pub fn ensure_default_development_device_image(
        root: &std::path::Path,
    ) -> Result<std::path::PathBuf> {
        Self::ensure_default_development_device_image_with_min_bytes(
            root,
            DEFAULT_LOCAL_FILESYSTEM_DEVELOPMENT_DEVICE_IMAGE_BYTES,
        )
    }

    fn ensure_default_development_device_image_with_min_bytes(
        root: &std::path::Path,
        min_image_bytes: u64,
    ) -> Result<std::path::PathBuf> {
        fs::create_dir_all(root).map_err(|source| {
            FileSystemError::Store(StoreError::Io {
                operation: "create_default_development_metadata_dir",
                path: root.to_path_buf(),
                source,
            })
        })?;
        let device_dir = root.join(DEFAULT_DEVELOPMENT_DEVICE_DIR);
        fs::create_dir_all(&device_dir).map_err(|source| {
            FileSystemError::Store(StoreError::Io {
                operation: "create_default_development_device_dir",
                path: device_dir.clone(),
                source,
            })
        })?;
        let device_path = root
            .join(DEFAULT_DEVELOPMENT_DEVICE_DIR)
            .join(DEFAULT_DEVELOPMENT_DEVICE_IMAGE);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&device_path)
            .map_err(|source| {
                FileSystemError::Store(StoreError::Io {
                    operation: "open_default_development_device_image",
                    path: device_path.clone(),
                    source,
                })
            })?;
        let len = file.metadata().map_err(|source| {
            FileSystemError::Store(StoreError::Io {
                operation: "metadata_default_development_device_image",
                path: device_path.clone(),
                source,
            })
        })?;
        let target_len =
            min_image_bytes.max(DEFAULT_LOCAL_FILESYSTEM_DEVELOPMENT_DEVICE_IMAGE_BYTES);
        if len.len() < target_len {
            // Only size a freshly-created device file (len == 0).
            // If the file already has content (a pre-existing pool),
            // leave its size alone: the pool label on disk is the
            // authority for the device capacity, and resizing the
            // backing file behind the label's back causes a
            // DeviceLayoutV1 device size mismatch on re-open.
            if len.len() == 0 {
                file.set_len(target_len)
            } else {
                Ok(())
            }
            .map_err(|source| {
                FileSystemError::Store(StoreError::Io {
                    operation: "size_default_development_device_image",
                    path: device_path.clone(),
                    source,
                })
            })?;
        }
        Ok(device_path)
    }

    #[allow(dead_code)]
    /// Create a pool backed by block devices for object data, using a
    /// metadata directory for pool labels and markers.
    pub fn block_device_pool(
        metadata_dir: &std::path::Path,
        block_devices: &[std::path::PathBuf],
        encryption: Option<EncryptionConfig>,
        compression: Option<CompressionConfig>,
        options: &StoreOptions,
    ) -> Result<Pool> {
        Self::block_device_pool_with_recovery_policy(
            metadata_dir,
            block_devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            encryption,
            compression,
            options,
            RecoveryPolicy::default(),
        )
    }

    fn block_device_pool_with_recovery_policy(
        metadata_dir: &std::path::Path,
        block_devices: &[std::path::PathBuf],
        pool_name: &str,
        pool_redundancy_policy: PoolRedundancyPolicy,
        encryption: Option<EncryptionConfig>,
        compression: Option<CompressionConfig>,
        options: &StoreOptions,
        recovery_policy: RecoveryPolicy,
    ) -> Result<Pool> {
        let (config, properties) = Self::block_device_pool_config(
            metadata_dir, block_devices, pool_name, pool_redundancy_policy, encryption, compression,
        )?;
        let pool = if recovery_policy.allows_device_rebuild() {
            Pool::open_missing_member_rebuild_existing(config, properties, options)?
        } else if recovery_policy.allows_any_mutation() {
            Pool::create(config, properties, options)?
        } else {
            Pool::open_read_only_existing(config, properties, options)?
        };
        Ok(pool)
    }

    fn block_device_pool_config(
        metadata_dir: &std::path::Path,
        block_devices: &[std::path::PathBuf],
        pool_name: &str,
        pool_redundancy_policy: PoolRedundancyPolicy,
        encryption: Option<EncryptionConfig>,
        compression: Option<CompressionConfig>,
    ) -> Result<(PoolConfig, PoolProperties)> {
        let mut devices: Vec<DeviceConfig> = Vec::with_capacity(block_devices.len());
        for dev_path in block_devices.iter() {
            let backing = Self::byte_addressable_device_backing(dev_path)?;
            devices.push(DeviceConfig {
                media_class: DeviceMediaClass::Ssd,
                path: dev_path.clone(),
                backing,
                class: DeviceClass::Data,
                kind: DeviceKind::Block {
                    path: dev_path.clone(),
                },
                encryption: encryption.clone(),
                compression: compression.clone(),
            });
        }
        let config = PoolConfig {
            name: pool_name.into(),
            root_path: metadata_dir.to_path_buf(),
            devices,
        };
        let properties = PoolProperties {
            redundancy_policy: pool_redundancy_policy,
            ..PoolProperties::default()
        };
        Ok((config, properties))
    }

    pub fn byte_addressable_device_backing(path: &std::path::Path) -> Result<DeviceBacking> {
        match tidefs_pool_scan::classify_pool_device_backing(path).map_err(|source| {
            FileSystemError::Store(StoreError::Io {
                operation: "pool_device_backing",
                path: path.to_path_buf(),
                source,
            })
        })? {
            tidefs_pool_scan::PoolDeviceBacking::BlockDevice => Ok(DeviceBacking::BlockDevice),
            tidefs_pool_scan::PoolDeviceBacking::RegularFileDev => {
                Ok(DeviceBacking::RegularFileDev)
            }
        }
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(root, StoreOptions::default())
    }

    /// Open with a dedicated log device (Separate Intent LOG) device for
    /// synchronous-write acceleration.
    ///
    /// The log device receives ZIL intent-log writes first, acknowledges
    /// them immediately after `fdatasync`, and defers the bulk data-device
    /// writes to the next COMMIT_GROUP commit.  This bounds sync-write latency
    /// to the speed of the fast device (e.g. NVMe SSD) without forcing all
    /// data writes through it.
    ///
    /// The `log_device_device_path` must point to a regular file or block
    /// device on a fast storage medium.  The pool label records the
    /// data pool uses the same hidden regular-file development image as
    /// [`PoolDatasetOwner::open`] unless explicit block devices are supplied.
    pub fn open_with_log_device(
        root: impl AsRef<Path>,
        log_device_device_path: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::open_with_log_device_and_options(
            root,
            log_device_device_path,
            StoreOptions::default(),
        )
    }

    /// Open with a dedicated log device and explicit store options.
    pub fn open_with_log_device_and_options(
        root: impl AsRef<Path>,
        log_device_device_path: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<Self> {
        let log_device_path = log_device_device_path.as_ref().to_path_buf();
        let fs = Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: default_root_authentication_key()?,
                encryption: None,
                compression: None,
                log_device_device_path: Some(log_device_path),
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )?;
        Ok(fs)
    }

    pub fn open_with_options(root: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        Self::open_with_allocator_policy(root, options, LocalStorageAllocatorPolicy::default())
    }

    /// Attempt to open with device-level per-object encryption enabled.
    ///
    /// Currently fails closed until TFR-006 raw-store bypasses are removed or
    /// proven raw-only for mounted filesystem operation.
    pub fn open_with_encryption(
        root: impl AsRef<Path>,
        options: StoreOptions,
        encryption: EncryptionConfig,
    ) -> Result<Self> {
        let key = encryption.key.clone();
        let mut fs = Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: default_root_authentication_key()?,
                encryption: Some(encryption),
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )?;
        fs.encryption_key = Some(key);
        Ok(fs)
    }

    /// Attempt to open with device-level per-object compression enabled.
    ///
    /// Currently fails closed until TFR-006 raw-store bypasses are removed or
    /// proven raw-only for mounted filesystem operation.
    pub fn open_with_compression(
        root: impl AsRef<Path>,
        options: StoreOptions,
        compression: CompressionConfig,
    ) -> Result<Self> {
        Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: default_root_authentication_key()?,
                encryption: None,
                compression: Some(compression),
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
    }

    /// Attempt to open with device-level encryption and compression enabled.
    ///
    /// Currently fails closed until TFR-006 raw-store bypasses are removed or
    /// proven raw-only for mounted filesystem operation.
    pub fn open_with_encryption_and_compression(
        root: impl AsRef<Path>,
        options: StoreOptions,
        encryption: EncryptionConfig,
        compression: CompressionConfig,
    ) -> Result<Self> {
        let key = encryption.key.clone();
        let mut fs = Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: default_root_authentication_key()?,
                encryption: Some(encryption),
                compression: Some(compression),
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )?;
        fs.encryption_key = Some(key);
        Ok(fs)
    }

    pub fn open_with_allocator_policy(
        root: impl AsRef<Path>,
        options: StoreOptions,
        allocator_policy: LocalStorageAllocatorPolicy,
    ) -> Result<Self> {
        Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy,
                root_authentication_key: default_root_authentication_key()?,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
    }

    /// Open a filesystem backed by block devices for object data.
    ///
    /// `metadata_dir` is a directory for pool metadata (labels, markers).
    /// `block_devices` are the raw block devices that store object data.
    /// The label areas on each device are reserved; data starts after the
    /// pool label region.
    pub fn open_with_block_devices(
        metadata_dir: impl AsRef<Path>,
        block_devices: &[std::path::PathBuf],
        options: StoreOptions,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<Self> {
        Self::open_with_block_devices_and_recovery_policy(
            metadata_dir,
            block_devices,
            "tidefs",
            PoolRedundancyPolicy::default(),
            options,
            root_authentication_key,
            RecoveryPolicy::default(),
        )
    }

    /// Open a filesystem backed by block devices with an explicit recovery policy.
    ///
    /// Read-only policy is useful for catalog/status inspection of an already
    /// mounted pool: it loads the committed root without replaying unrelated
    /// live write intents from another process.
    pub fn open_with_block_devices_and_recovery_policy(
        metadata_dir: impl AsRef<Path>,
        block_devices: &[std::path::PathBuf],
        pool_name: &str,
        pool_redundancy_policy: PoolRedundancyPolicy,
        options: StoreOptions,
        root_authentication_key: RootAuthenticationKey,
        recovery_policy: RecoveryPolicy,
    ) -> Result<Self> {
        let metadata_path = metadata_dir.as_ref();
        Self::open_named_pool_with_allocator_policy_and_root_authentication_key(
            metadata_path,
            pool_name,
            pool_redundancy_policy,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy,
                block_devices: Some(block_devices),
            },
        )
    }

    /// Attempt to open a block-device-backed filesystem with encryption enabled.
    ///
    /// Currently fails closed until TFR-006 raw-store bypasses are removed or
    /// proven raw-only for mounted filesystem operation. The metadata
    /// directory remains the pool-label and marker location.
    pub fn open_with_block_devices_and_encryption(
        metadata_dir: impl AsRef<Path>,
        block_devices: &[std::path::PathBuf],
        options: StoreOptions,
        root_authentication_key: RootAuthenticationKey,
        encryption: EncryptionConfig,
    ) -> Result<Self> {
        Self::open_with_allocator_policy_and_root_authentication_key(
            metadata_dir.as_ref(),
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key,
                encryption: Some(encryption),
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: Some(block_devices),
            },
        )
    }

    /// Attempt to open a development default filesystem with encryption enabled.
    ///
    /// Currently fails closed until TFR-006 raw-store bypasses are removed or
    /// proven raw-only for mounted filesystem operation.
    pub fn open_with_root_authentication_key_and_encryption(
        root: impl AsRef<Path>,
        options: StoreOptions,
        root_authentication_key: RootAuthenticationKey,
        encryption: EncryptionConfig,
    ) -> Result<Self> {
        Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key,
                encryption: Some(encryption),
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
    }

    pub fn open_with_root_authentication_key(
        root: impl AsRef<Path>,
        options: StoreOptions,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<Self> {
        Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
    }

    pub fn open_with_allocator_policy_and_root_authentication_key(
        root: impl AsRef<Path>,
        config: LocalFileSystemOpenConfig<'_>,
    ) -> Result<Self> {
        Self::open_named_pool_with_allocator_policy_and_root_authentication_key(
            root,
            "tidefs",
            PoolRedundancyPolicy::default(),
            config,
        )
    }

    pub fn open_named_pool_with_allocator_policy_and_root_authentication_key(
        root: impl AsRef<Path>,
        pool_name: &str,
        pool_redundancy_policy: PoolRedundancyPolicy,
        config: LocalFileSystemOpenConfig<'_>,
    ) -> Result<Self> {
        Self::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
            root,
            pool_name,
            pool_redundancy_policy,
            "root",
            config,
        )
    }

    /// Resolve a selected filesystem's mounted access policy without granting
    /// writable Pool, recovery, or filesystem authority.
    pub fn probe_named_pool_filesystem_dataset_access_readonly(
        root: impl AsRef<Path>,
        pool_name: &str,
        pool_redundancy_policy: PoolRedundancyPolicy,
        dataset_path: &str,
        config: MountedAccessReadonlyProbeConfig<'_>,
    ) -> Result<MountedAccessReadonlyProbe> {
        let MountedAccessReadonlyProbeConfig {
            pending_removal_recovery_key,
            options,
            allocator_policy,
            encryption,
            compression,
            block_devices,
        } = config;
        allocator_policy.validate()?;
        MountedOpenRecoveryAuthority::reject_device_transforms(
            encryption.as_ref(),
            compression.as_ref(),
        )?;
        let root_path = root.as_ref().to_path_buf();
        let pool = if let Some(devices) = block_devices {
            let (config, properties) = Self::block_device_pool_config(
                &root_path, devices, pool_name, pool_redundancy_policy, encryption, compression,
            )?;
            if pending_removal_recovery_key.is_some() {
                Pool::open_for_mount_access_probe(config, properties, &options)?
            } else {
                Pool::open_read_only_existing(config, properties, &options)?
            }
        } else {
            let min_image_bytes = Self::hidden_regular_file_dev_image_bytes_for_content_capacity(
                allocator_policy.content_capacity_bytes,
            )?;
            Self::default_development_pool_with_min_image_bytes(
                &root_path,
                &options,
                encryption,
                compression,
                min_image_bytes,
                RecoveryPolicy::ReadOnly,
            )?
        };
        if pool.is_locked() {
            return Err(FileSystemError::DatasetLocked {
                reason: "encrypted pool opened without encryption key; supply a key to unlock"
                    .into(),
            });
        }
        let pending_removal = pool.pending_device_removal_path()?.is_some();
        let runtime = PoolRuntime::open(pool)?;
        if pending_removal && (runtime.is_unpublished() || !runtime.dataset_catalog().contains("root")) {
            return Err(FileSystemError::CorruptState {
                reason: "pending device removal requires an existing canonical filesystem root",
            });
        }
        if runtime.is_unpublished() {
            return Ok(MountedAccessReadonlyProbe::NoPublishedCatalog);
        }
        if dataset_path == "root" && !runtime.dataset_catalog().contains("root") {
            return Ok(MountedAccessReadonlyProbe::MissingRootFilesystem);
        }
        let dataset_id = runtime
            .dataset_catalog()
            .mount_lookup(dataset_path)
            .map_err(|_| FileSystemError::CorruptState {
                reason: "selected filesystem dataset is absent from the canonical catalog",
            })?;
        let Some((_path, _parent, dataset_type, _txg, _flags, lifecycle_state)) =
            runtime.dataset_catalog().get_by_id(&dataset_id)
        else {
            return Err(FileSystemError::CorruptState {
                reason: "mounted dataset id is absent from the canonical catalog",
            });
        };
        if dataset_type != DatasetType::Filesystem {
            return Err(FileSystemError::CorruptState {
                reason: "mounted dataset typed root is not a filesystem",
            });
        }
        if lifecycle_state.to_u8() != 0 {
            return Err(FileSystemError::CorruptState {
                reason: "mounted filesystem dataset is not active",
            });
        }
        if pending_removal {
            let key = pending_removal_recovery_key.ok_or(FileSystemError::CorruptState {
                reason: "pending device removal requires mount root authentication",
            })?;
            let bytes = runtime.load_dataset_root(dataset_id, DatasetRootKind::Filesystem)?;
            validate_root_authentication_record(&decode_root_commit(&bytes)?, key)?;
        }
        mounted_access_readonly_from_catalog(runtime.dataset_catalog(), dataset_path)
            .map(MountedAccessReadonlyProbe::Resolved)
    }

    /// Open the exact filesystem dataset root selected by the canonical Pool
    /// catalog. The dataset path is resolved before filesystem recovery, so a
    /// named mount never reuses the root filesystem's committed graph.
    pub fn open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
        root: impl AsRef<Path>,
        pool_name: &str,
        pool_redundancy_policy: PoolRedundancyPolicy,
        dataset_path: &str,
        config: LocalFileSystemOpenConfig<'_>,
    ) -> Result<Self> {
        let LocalFileSystemOpenConfig {
            options,
            allocator_policy,
            root_authentication_key,
            encryption,
            compression,
            log_device_device_path,
            recovery_policy,
            block_devices,
        } = config;
        allocator_policy.validate()?;
        // Fail closed until TFR-006 moves mounted content and recovery paths
        // behind one transform-aware authority and the raw-store inventory
        // has no blocked production rows.
        MountedOpenRecoveryAuthority::reject_device_transforms(
            encryption.as_ref(),
            compression.as_ref(),
        )?;
        let root_path = root.as_ref().to_path_buf();
        let key_for_struct = encryption.as_ref().map(|c| c.key.clone());
        let store = if let Some(devices) = block_devices {
            Self::block_device_pool_with_recovery_policy(
                &root_path,
                devices,
                pool_name,
                pool_redundancy_policy,
                encryption.clone(),
                compression.clone(),
                &options,
                recovery_policy,
            )?
        } else {
            let min_image_bytes = Self::hidden_regular_file_dev_image_bytes_for_content_capacity(
                allocator_policy.content_capacity_bytes,
            )?;
            Self::default_development_pool_with_min_image_bytes(
                &root_path,
                &options,
                encryption,
                compression,
                min_image_bytes,
                recovery_policy,
            )?
        };
        // Check locked-dataset condition: import an encrypted pool without
        // a key and refuse all I/O until the operator supplies one.
        if store.is_locked() {
            return Err(FileSystemError::DatasetLocked {
                reason: "encrypted pool opened without encryption key; supply a key to unlock"
                    .into(),
            });
        }
        let background_scrub_pool_config = store.config().clone();
        let background_scrub_pool_properties = store.properties().clone();
        let mut store = PoolRuntime::open(store)?;
        check_crash_hook(CrashInjectionPoint::RecoveryBeforeRootSelect);
        let unpublished = store.is_unpublished();
        let missing_root = dataset_path == "root" && !store.dataset_catalog().contains("root");
        let (state, mounted_dataset_id, pending_replicated_repair_reconciliations) = if unpublished
            || missing_root
        {
            if dataset_path != "root" {
                return Err(FileSystemError::CorruptState {
                    reason: "named filesystem dataset is absent from an unpublished Pool",
                });
            }
            if !recovery_policy.allows_any_mutation() {
                return Err(FileSystemError::CorruptState {
                    reason: "read-only open requires an existing canonical filesystem root",
                });
            }
            if !unpublished {
                // Do not publish a root with a different key over a catalog
                // whose filesystem roots are already authenticated.
                for (_, id, kind, _, _, _) in store.dataset_catalog().list_all() {
                    if kind == DatasetType::Filesystem {
                        let bytes = store.load_dataset_root(id, DatasetRootKind::Filesystem)?;
                        validate_root_authentication_record(
                            &decode_root_commit(&bytes)?,
                            root_authentication_key,
                        )?;
                    }
                }
            }
            let state = initial_state();
            let signed = prepare_initial_filesystem_transaction(
                store.pool_mut(),
                &state,
                state.generation.max(ROOT_COMMIT_MIN_TRANSACTION_ID),
                root_authentication_key,
            )?;
            let root_bytes = encode_root_commit(&signed);
            store.create_dataset_with_root(
                "root",
                tidefs_pool_runtime::ROOT_DATASET_ID,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::default(),
                signed.generation,
                &root_bytes,
            )?;
            (state, tidefs_pool_runtime::ROOT_DATASET_ID, Vec::new())
        } else {
            let dataset_id = store
                .dataset_catalog()
                .mount_lookup(dataset_path)
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "selected filesystem dataset is absent from the canonical catalog",
                })?;
            let Some((_path, _parent, dataset_type, _txg, _flags, lifecycle_state)) =
                store.dataset_catalog().get_by_id(&dataset_id)
            else {
                return Err(FileSystemError::CorruptState {
                    reason: "mounted dataset id is absent from the canonical catalog",
                });
            };
            if dataset_type != DatasetType::Filesystem {
                return Err(FileSystemError::CorruptState {
                    reason: "mounted dataset typed root is not a filesystem",
                });
            }
            if lifecycle_state.to_u8() != 0 {
                return Err(FileSystemError::CorruptState {
                    reason: "mounted filesystem dataset is not active",
                });
            }
            let (state, _root, pending_repair) =
                recover_canonical_committed_state_for_dataset_admitting_pending_replicated_repair(
                    &mut store,
                    dataset_id,
                    root_authentication_key,
                    recovery_policy,
                )?;
            (state, dataset_id, pending_repair)
        };
        let (filesystem, recovered_generation, pending_device_removal_recovery) =
            Self::assemble_filesystem_engine(
                &mut store,
                &root_path,
                dataset_path,
                mounted_dataset_id,
                state,
                allocator_policy,
                root_authentication_key,
                key_for_struct,
                log_device_device_path.as_deref(),
                recovery_policy,
                !pending_replicated_repair_reconciliations.is_empty(),
            )?;
        let mut fs = Self {
            store,
            filesystem: Box::new(filesystem),
            parked_filesystems: BTreeMap::new(),
            write_chunk_workers: content::WriteChunkWorkers::with_budget(options.worker_budget.clone()),
            scrub_workers: scrub::ScrubRepairWorkers::new(options.worker_budget.clone()),
            worker_budget: options.worker_budget.clone(),
            secondary_mountpoints: BTreeMap::new(),
            idle_reclaim: false,
        };
        fs.apply_write_worker_policy();

        if !pending_replicated_repair_reconciliations.is_empty() {
            fs.reconcile_pending_replicated_repairs_before_owner(
                pending_replicated_repair_reconciliations,
            )?;
            fs.rebuild_capacity_authority_from_committed_content()?;
        }

        if fs.store.pool().pending_device_removal_path()?.is_some() {
            if !recovery_policy.allows_any_mutation() {
                return Err(FileSystemError::CorruptState {
                    reason: "read-only mount refuses pending device removal recovery",
                });
            }
            let resumed = fs.resume_pending_mounted_device_removal()?.ok_or(
                FileSystemError::CorruptState {
                    reason: "pending device removal marker disappeared during mounted recovery",
                },
            )?;
            if !resumed.complete || resumed.objects_failed > 0 {
                return Err(FileSystemError::CorruptState {
                    reason: "pending device removal evacuation remains incomplete",
                });
            }
        }

        if pending_device_removal_recovery {
            fs.rebuild_capacity_authority_from_committed_content()?;
        }

        // Replay BLAKE3-verified namespace intent-log segments recorded by
        // the mutation intent log (tidefs-intent-log). This complements the
        // data-path intent log replay already performed by
        // load_latest_committed_state. If no segments exist, replay is a no-op.
        if recovery_policy.allows_replay() {
            let intent_log_dir = root_path.join("intent_log");
            let applied_txg = recovered_generation;
            let vfs = crate::vfs_engine_impl::VfsLocalFileSystem::new(fs);
            let mut replay_engine = tidefs_recovery_loop::replay::ReplayEngine::new(applied_txg);
            match replay_engine.replay_intent_log(&intent_log_dir, &vfs) {
                Ok(outcome) => {
                    if let tidefs_recovery_loop::replay::ReplayOutcome::ReplayComplete {
                        replayed,
                        skipped,
                    } = outcome
                    {
                        if replayed > 0 {
                            eprintln!(
                                "intent replay: replayed {replayed} namespace intent record(s), skipped {skipped}"
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!(
                        "warning: intent replay failed: {e}; continuing without namespace intent replay"
                    );
                }
            }
            fs = vfs.into_inner();
        }

        // Register the root dataset in the domain registry for clone-family
        // space accounting. Each dataset gets its own domain; clones inherit
        // their origin's domain via inherit_domain.
        {
            let root_domain = SpaceDomainId(1);
            let counters = fs.filesystem.state.space_accounting.domain_counters();
            match fs
                .filesystem
                .domain_registry
                .create_domain(root_domain, counters)
            {
                Ok(()) => {
                    fs.filesystem.state.space_accounting.set_domain(root_domain);
                }
                Err(e) => {
                    eprintln!("warning: failed to create root space domain: {e:?}, using NONE");
                    fs.filesystem
                        .state
                        .space_accounting
                        .set_domain(SpaceDomainId::NONE);
                }
            }
        }

        // Build the background scheduler, register all services, and start
        // the runtime thread. The runtime drives BackgroundOrphanReclamation
        // and BackgroundScrubber under per-tick budget without blocking mount.
        if recovery_policy.allows_any_mutation() {
            let mut scheduler = BackgroundScheduler::new(ServiceBudget::DEFAULT_TICK);

            let orphan_reclamation = BackgroundOrphanReclamation::new(
                Arc::clone(&fs.orphan_index),
                Arc::clone(&fs.pending_orphan_deletions),
            );
            scheduler.register(Box::new(orphan_reclamation));

            // Online extent-map defragmentation runs at BestEffort priority
            // (mapped from JobKind::Defrag). It never starves critical,
            // latency-sensitive, or throughput-priority lanes.
            #[cfg(feature = "data-policy")]
            if let Some(ref em_shared) = fs.extent_maps_shared {
                let defrag_store = FilesystemExtentMapStore::new(Arc::clone(em_shared));
                let defrag_svc = OnlineDefragService::new(
                    JobId(200),
                    Box::new(defrag_store),
                    4096, // min_extent_size: 4 KiB
                )
                .with_stats_sink(Arc::clone(
                    fs.online_defrag_stats
                        .as_ref()
                        .expect("mounted defrag statistics"),
                ));
                let _ = scheduler.register_incremental_job("online-defrag", defrag_svc);
            }

            let scrub_interval_secs = options.background_scrub_interval_secs;
            if scrub_interval_secs > 0 {
                // Shared flag: background scrubber sets it when corruption is
                // detected, and tick_background_services Duty 3 consumes it to
                // trigger repair scheduling and dispatch.
                let corruption_flag = Arc::new(AtomicBool::new(false));
                fs.scrub_corruption_detected = Some(Arc::clone(&corruption_flag));
                let scrubber = BackgroundScrubber::new(
                    background_scrub_pool_config,
                    background_scrub_pool_properties,
                    options,
                    root_authentication_key,
                    DatasetId::from_bytes(fs.mounted_dataset_id),
                    Duration::from_secs(scrub_interval_secs),
                    corruption_flag,
                );
                scheduler.register(Box::new(scrubber));
            }

            fs.background_scheduler = Some(BackgroundSchedulerRuntime::start(
                scheduler,
                Duration::from_secs(1),
            ));
        }

        // Mount-time repair is intentionally not run during open (#6317).
        // Create/import/mount/remount recovery is committed-root selection
        // plus intent-log replay under policy (load_latest_committed_state and
        // CommitGroupRecovery) -- that is the single authority. Repair (scrub
        // -> schedule -> dispatch) runs only
        // through background services or explicit operator invocation, not
        // as automatic mount-time mutation.
        if recovery_policy.allows_repair_writeback() {
            eprintln!(
                "recovery: mount-time repair skipped; repair runs through background services only"
            );
        }
        fs.finish_mounted_filesystem_open()?;
        Ok(fs)
    }

    fn finish_mounted_filesystem_open(&mut self) -> Result<()> {
        let recovery_policy = self.filesystem.recovery_policy;
        // Load persisted feature flags from the object store (Phase 3).
        // A missing record means no features. A present non-current or
        // unresolved record is corrupt and must not silently disable gates.
        if let Some(bytes) = self
            .store
            .pool()
            .primary_store()
            .get(self.object_keyspace().feature_flags_roots())?
        {
            let roots = decode_feature_flags_root_record(&bytes)?;
            if !roots.is_empty() {
                self.filesystem.feature_flags =
                    tidefs_dataset_feature_flags::FeatureFlags::load(self.store.pool(), &roots)
                        .map_err(map_feature_flags_load_error)?;
            }
        }

        // Gate mount: refuse if dataset features are incompatible with this
        // tidefs version. Unknown incompat features are a hard gate; unknown
        // ro_compat features force read-only but allow mount.
        let supported = SupportedFeaturesV1::current();
        match self
            .filesystem
            .feature_flags
            .check_upgrade_gate(supported.as_slice())
        {
            tidefs_dataset_feature_flags::MountCheckResult::Refused { .. } => {
                return Err(FileSystemError::CorruptState {
                    reason: "dataset feature flags refused mount: unknown incompat features",
                });
            }
            tidefs_dataset_feature_flags::MountCheckResult::ReadOnly { .. } => {
                eprintln!("warning: dataset mounted read-only due to unknown ro_compat features");
            }
            tidefs_dataset_feature_flags::MountCheckResult::ReadWrite => {}
        }

        #[cfg(not(feature = "data-policy"))]
        {
            if feature_flags_select_data_policy(&self.filesystem.feature_flags) {
                return Err(FileSystemError::Unsupported {
                    operation: "mount filesystem with persisted data-policy feature flags",
                    reason: "compression and dedup feature flags require the data-policy feature",
                });
            }
            if properties_select_compression(self.pool_properties()) {
                return Err(FileSystemError::Unsupported {
                    operation: "mount filesystem with persisted compression policy",
                    reason: "compression properties require the data-policy feature",
                });
            }
        }

        #[cfg(feature = "data-policy")]
        {
            // Priority: lz4 > zstd > off. Only one algorithm is active at a
            // time and governs mounted-filesystem content writes.
            let (policy, source) = self.resolve_effective_compression_policy()?;
            self.content_compression_policy = policy;
            self.compression_policy_source = source;
            self.filesystem.state.content_compression_policy =
                self.content_compression_policy.clone();

            // Resolve per-dataset dedup policy from persisted feature flags.
            let dedup_name =
                tidefs_types_dataset_feature_flags_core::FeatureName::from_str("org.tidefs:dedup")
                    .expect("org.tidefs:dedup is a valid FeatureName");
            if self.filesystem.feature_flags.is_enabled(&dedup_name) {
                self.dedup_enabled = true;
            }
        }

        // Gate mount: refuse if lifecycle forbids (DESTROYING, TOMBSTONE, or poisoned).
        // This is the canonical mount-time lifecycle check that makes Phases 1-6
        // of the dataset lifecycle state machine have runtime effect.
        if let Err(_e) = self.lifecycle.check_mount("") {
            return Err(FileSystemError::CorruptState {
                reason: "dataset lifecycle refused mount",
            });
        }
        // Mount-time orphan cleanup: synchronously reconcile every orphan
        // (nlink==0 after unclean shutdown) before accepting I/O. Exact
        // content keys are queued through strict Pool authority and made
        // durable before the cleanup root; no raw content scan participates.
        // A pool opened with a present but administratively excluded mirror
        // member cannot publish cleanup. Keep its committed orphan record for
        // a future full-width open, rather than mutate the read view or fail
        // the mount needed to readmit the member.
        // BackgroundOrphanReclamation handles incremental runtime orphans.
        if recovery_policy.allows_any_mutation() && self.store.pool().has_data_placement_width()? {
            self.reconcile_zero_link_orphans();
            let cleanup = self.cleanup_orphans()?;
            if !cleanup.is_idle() {
                self.do_commit()?;
                self.store.pool_mut().sync_all()?;
            }
        }

        Ok(())
    }

    // Build one filesystem projection from authenticated state using the
    // already-open Pool. This does not open a second Pool or import lock.
    #[allow(clippy::too_many_arguments)]
    fn assemble_filesystem_engine(
        store: &mut PoolRuntime,
        root_path: &Path,
        dataset_path: &str,
        mounted_dataset_id: DatasetId,
        mut state: FileSystemState,
        allocator_policy: LocalStorageAllocatorPolicy,
        root_authentication_key: RootAuthenticationKey,
        key_for_struct: Option<StoreEncryptionKey>,
        log_device_device_path: Option<&Path>,
        recovery_policy: RecoveryPolicy,
        pending_replicated_repair_recovery: bool,
    ) -> Result<(FilesystemDatasetEngine, u64, bool)> {
        let mounted_quota_bytes =
            mounted_space_quota_from_catalog(store.dataset_catalog(), dataset_path)?;
        let open_recovery = MountedOpenRecoveryAuthority::raw_only_for_dataset(
            store.pool_mut(),
            mounted_dataset_id,
            root_authentication_key,
            recovery_policy,
        );
        debug_assert_eq!(
            open_recovery.transform_mode(),
            MountedOpenRecoveryTransformMode::RawOnlyNoDeviceTransforms
        );
        debug_assert_eq!(
            open_recovery.transform_ordering_boundary(),
            MOUNTED_RECOVERY_TRANSFORM_ORDERING
        );
        let prepared_inode_reservation_end = if recovery_policy.allows_any_mutation() {
            read_prepared_inode_reservation(open_recovery.store, open_recovery.keyspace)?
        } else {
            0
        };
        state
            .inode_authority
            .advance_next_inode_id(prepared_inode_reservation_end);
        // Clear any export holds that survived a crash. Export sessions
        // cannot survive pool reopen, so any remaining export-tagged
        // holds are stale and must be released.
        for record in state.snapshots.values_mut() {
            if record.hold_tag.as_deref() == Some("export") {
                record.hold_count = record.hold_count.saturating_sub(1);
                record.hold_tag = None;
            }
        }

        // Load intent log for operational use (crash replay was already
        // handled by load_latest_committed_state above).
        let mut intent_log = open_recovery.load_operational_intent_log()?;
        // Wire the log device into the intent log for future writes.
        if let Some(log_device_path) = log_device_device_path {
            intent_log.open_log_device(log_device_path)?;
        }

        // Load persisted quota table; start empty if missing or corrupt.
        state.quota_table = open_recovery.load_quota_table();
        // The canonical catalog property is the quota configuration
        // authority. Persisted space counters retain usage, but an older
        // counter value must not override a set, cleared, or inherited
        // `space.quota` property when the dataset is reopened.
        state
            .space_accounting
            .set_quota(mounted_quota_bytes.unwrap_or(0));

        // Load persisted orphan index; start empty if missing or corrupt.
        let orphan_index_inner = open_recovery.load_orphan_index();
        // Production recovery must not call run_fsck during mount: fsck is
        // an explicit operator command, not a mount-time recovery authority.
        // The caller's RecoveryPolicy governs all state loading and replay.
        // Run commit_group journal recovery to replay torn commit_groups and
        // determine the true next_commit_group_id. This runs after the
        // filesystem state is loaded (root selection + intent-log replay) so
        // the recovered journal records can be reconciled against the loaded
        // committed state. Recovery is best-effort: failures are logged and
        // the mount continues with the generation-derived commit_group.
        let recovered_generation = open_recovery.recover_commit_group_generation(state.generation);

        let generation = recovered_generation;
        // Construct the filesystem dataset capacity projection from its
        // configured logical ceiling and committed content usage. Physical
        // capacity remains owned and queried live through PoolRuntime.
        let pending_device_removal_recovery = open_recovery.has_pending_device_removal()?;
        let pending_device_replacement_recovery =
            open_recovery.has_device_replacement_predecessor_resume();
        let pending_device_lifecycle_recovery =
            pending_device_removal_recovery || pending_device_replacement_recovery;
        let dataset_capacity = {
            let block_size = StatfsResult::DEFAULT_BLOCK_SIZE as u32;
            let root_reserve_bytes = 0; // no root reserve in local-filesystem policy
            let total_bytes = allocator_policy.content_capacity_bytes;
            // Reconstruct committed content bytes from TideFS content objects
            // rather than raw object-store usage. The raw pool counter includes
            // metadata/log bytes, while LocalStorageAllocatorPolicy's capacity
            // is the user-content ceiling enforced by fallocate/write paths.
            let used_bytes =
                if pending_device_lifecycle_recovery || pending_replicated_repair_recovery {
                    // The authenticated predecessor state can temporarily carry
                    // older embedded receipt generations during Pool lifecycle
                    // or replicated-repair recovery.
                    // Keep admission conservatively closed until mounted recovery
                    // copy-on-writes those manifests and then rebuilds capacity
                    // from ordinary exact receipt authority below.
                    total_bytes
                } else {
                    open_recovery
                        .committed_content_used_bytes(&state)?
                        .min(total_bytes)
                };
            let mut counters = *state.space_accounting.counters();
            if !pending_device_lifecycle_recovery
                && !pending_replicated_repair_recovery
                && counters.logical_used_bytes < used_bytes
            {
                counters.logical_used_bytes = used_bytes;
                state.space_accounting =
                    SpaceAccounting::new(counters, state.space_accounting.domain_id());
            }
            if pending_device_lifecycle_recovery || pending_replicated_repair_recovery {
                counters.logical_used_bytes = used_bytes;
                let provisional =
                    SpaceAccounting::new(counters, state.space_accounting.domain_id());
                DatasetCapacityProjection::from_committed_accounting(
                    total_bytes,
                    &provisional,
                    block_size,
                    root_reserve_bytes,
                )
            } else {
                DatasetCapacityProjection::from_committed_accounting(
                    total_bytes,
                    &state.space_accounting,
                    block_size,
                    root_reserve_bytes,
                )
            }
        };
        drop(open_recovery);
        let reclaim_queue_inner = reclaim_persistence::load(
            &store,
            FilesystemObjectKeyspace::new(mounted_dataset_id),
        )?;
        // Reconstruct snapshot GC pins from the durable snapshot catalog.
        // Each snapshot root is pinned by full TraversalRoot identity so the GC
        // treats its object graph as reachable. Without this step, snapshot
        // reachability is lost across process restarts because the in-memory
        // GC pin set starts empty.
        let selected_id = store.dataset_catalog().lookup(dataset_path).map_err(|_| {
            FileSystemError::CorruptState {
                reason: "canonical Pool root has no selected filesystem dataset",
            }
        })?;
        if selected_id != mounted_dataset_id {
            return Err(FileSystemError::CorruptState {
                reason: "selected dataset catalog id differs from mounted filesystem id",
            });
        }

        let mut lifecycle = DatasetLifecycle::new();
        let mut expected_snapshot_catalog_names = BTreeSet::new();
        for record in state.snapshots.values() {
            if !snapshot::snapshot_record_retains_data(record) {
                continue;
            }
            lifecycle
                .pin_root(snapshot::snapshot_record_traversal_root(record)?)
                .map_err(|_| FileSystemError::CorruptState {
                    reason: "snapshot authority lifecycle pin set is full during reopen",
                })?;
            let catalog_name =
                snapshot::snapshot_record_catalog_name_for_dataset(record, dataset_path);
            if !snapshot::snapshot_catalog_entry_matches(
                store.dataset_catalog(),
                record,
                dataset_path,
                mounted_dataset_id,
            ) {
                return Err(FileSystemError::CorruptState {
                    reason: "canonical Pool catalog does not match filesystem snapshot state",
                });
            }
            let stored_root = store.load_snapshot_root(
                snapshot::snapshot_record_dataset_id_for_dataset(record, mounted_dataset_id),
            )?;
            let expected_root =
                snapshot::snapshot_record_typed_root_for_dataset(record, mounted_dataset_id)?;
            if stored_root != expected_root {
                return Err(FileSystemError::CorruptState {
                    reason: "canonical Pool snapshot root does not match filesystem snapshot state",
                });
            }
            let stored_source = store.load_root_reference(stored_root.source_reference)?;
            if PoolRuntime::dataset_root_reference(
                stored_root.source_reference.dataset_id,
                stored_root.source_reference.kind,
                stored_root.source_reference.semantic_generation,
                &stored_source,
            ) != stored_root.source_reference
            {
                return Err(FileSystemError::CorruptState {
                    reason:
                        "canonical Pool snapshot source root reference does not match its object",
                });
            }
            expected_snapshot_catalog_names.insert(catalog_name);
        }

        // Reconcile durable snapshot state into the canonical dataset catalog.
        // Only data-retaining snapshots and clones own dataset catalog entries;
        // bookmarks are lightweight replication anchors and do not pin roots.
        for (entry_name, _dataset_id, dataset_type, _txg, _flags, _state) in
            store.dataset_catalog().list_all()
        {
            if dataset_type == DatasetType::Snapshot
                && store
                    .dataset_catalog()
                    .lineage_parent(&entry_name)
                    .map_err(|_| FileSystemError::CorruptState {
                        reason: "snapshot authority lineage could not be inspected during reopen",
                    })?
                    == Some(mounted_dataset_id)
                && !expected_snapshot_catalog_names.contains(&entry_name)
            {
                return Err(FileSystemError::CorruptState {
                    reason:
                        "canonical Pool catalog contains a snapshot absent from filesystem state",
                });
            }
        }

        let pool_uuid = pool_uuid_from_path(root_path);
        let dataset_mount_id = allocate_local_dataset_mount_id(pool_uuid);

        // Share extent maps with the background online-defrag service.
        // We clone the Arc (reference-count bump), not the map, so the
        // defrag adapter modifies the same in-memory extent maps that the
        // filesystem uses.
        #[cfg(feature = "data-policy")]
        let extent_maps_shared = Arc::clone(&state.extent_maps);
        #[cfg(feature = "data-policy")]
        let online_defrag_stats = Arc::new(Mutex::new(DefragStats::default()));

        let extent_allocator = {
            let extent_maps = state.extent_maps.lock().unwrap();
            let mut allocator = ExtentAllocator::new();
            for (inode_id, extent_map) in extent_maps.iter() {
                let entries = extent_map.lookup_range(0, u64::MAX).map_err(|_| {
                    FileSystemError::CorruptState {
                        reason: "recovered extent map could not be enumerated",
                    }
                })?;
                allocator
                    .restore_inode_extents(inode_id.get(), &entries)
                    .map_err(|_| FileSystemError::CorruptState {
                        reason: "recovered extent map could not hydrate the live allocator",
                    })?;
            }
            allocator
        };

        let filesystem = FilesystemDatasetEngine {
            mounted_reclaim_cursor: None,
            checkpoint_reclaim_cursor: None,
            idle_reclaim_protection: None,
            idle_reclaim_preparation: None,
            idle_reclaim_evidence: recovery::ReclaimEntryEvidence::default(),
            publication_chunk_evidence: content::PublicationChunkEvidence::default(),
            idle_reclaim_error: None,
            idle_reclaim_turn_owed: false,
            #[cfg(feature = "quorum-write")]
            quorum_store: None,
            state,
            allocator_policy,
            extent_allocator,
            root_authentication_key,
            encryption_key: key_for_struct,
            dedup_index: RefCell::new(DedupIndex::new()),
            dedup_enabled: false,
            inode_cache: RefCell::new(InodeCache::new(InodeCachePolicy::default())),
            auto_commit: true,
            uncommitted_mutation_count: 0,
            max_uncommitted_mutations: DEFAULT_MAX_UNCOMMITTED_MUTATIONS,
            in_transaction: false,
            prepared_inode_reservation_end,
            prepared_inode_live_floor: prepared_inode_reservation_end,
            mutation_requires_reopen: false,
            replicated_repair_retry_only: false,
            pending_snapshot_root_rewrites: BTreeMap::new(),
            mutation_delta: None,
            mutation_recorded_commit_group_write: false,
            domain_registry: SpaceDomainRegistry::new(),
            state_before_transaction: None,
            write_admission: LocalWriteAdmission::new(Default::default())?,
            pending_permits: BTreeMap::new(),
            buffered_space: BTreeMap::new(),
            dirty_set: DirtySet::default(),
            intent_log,
            ack_receipts: LocalAckReceiptLedger::new(),
            intent_log_buffer: None,
            commit_group: CommitGroupStateMachine::with_starting_commit_group(
                CommitGroupConfig::default(),
                TxnGroupId(generation),
            ),
            #[cfg(feature = "policy-observation")]
            obligation_ledger: Box::new(ObligationLedger::new(
                allocator_policy.content_capacity_bytes / content_chunk_size() as u64,
            )),
            #[cfg(feature = "policy-observation")]
            budget_domain: BudgetDomain::new(
                BudgetDomainId::from_str("default"),
                "default".into(),
                allocator_policy.content_capacity_bytes,
                ReserveClass::Rebuild,
                allocator_policy.content_capacity_bytes / 10,
                allocator_policy.content_capacity_bytes / 5,
            ),
            auto_compaction_waste_threshold: DEFAULT_AUTO_COMPACTION_WASTE_THRESHOLD,
            orphan_index: Arc::new(Mutex::new(orphan_index_inner)),
            lifecycle,
            #[cfg(feature = "data-policy")]
            compression_policy_source: CompressionPolicySource::Default,
            feature_flags: FeatureFlags::new(),
            content_compression_policy: ContentCompressionPolicy::default(),
            pending_orphan_deletions: Arc::new(Mutex::new(Vec::new())),
            #[cfg(feature = "data-policy")]
            extent_maps_shared: Some(extent_maps_shared), // Arc::clone of state.extent_maps
            #[cfg(feature = "data-policy")]
            online_defrag_stats: Some(online_defrag_stats),
            background_scheduler: None,
            #[cfg(feature = "distributed-repair")]
            scrub_repair_schedule: None,
            scrub_corruption_detected: None,
            reclaim_queue: Arc::new(Mutex::new(reclaim_queue_inner)),
            deferred_rewrite_trims: Vec::new(),
            total_reclaim_drains: 0,
            total_reclaim_entries_drained: 0,
            page_cache: RefCell::new(PageCache::with_default_page_size()),
            dirty_page_tracker: RefCell::new(DirtyPageTracker::new()),
            page_reclaim_stats: RefCell::new(page_cache::reclaim::ReclaimStats::default()),
            writeback_range_tracker: Arc::new(Mutex::new(
                crate::dirty_page_tracker::DirtyPageTracker::new(),
            )),
            lock_tracker: RefCell::new(LockTracker::new()),
            dataset_mount_id,
            write_buffers: BTreeMap::new(),
            buffered_write_base_records: BTreeMap::new(),
            authenticated_content_allocation_cache: AuthenticatedContentAllocationCache::default(),
            write_buffer_config: WriteBufferConfig::default(),
            pool_uuid,
            fsync_stats: FsyncStats::default(),
            sync_gate: SyncGate::with_durable_commit_group(CommitGroupId(recovered_generation)),
            recovery_policy,
            dataset_capacity,
            mounted_dataset_id: *mounted_dataset_id.as_bytes(),
            mounted_dataset_path: dataset_path.to_string(),
            quota_hierarchy: None,
            quota_parent_map: HashMap::new(),
            #[cfg(feature = "replication-io")]
            placement_epoch: None,
            #[cfg(feature = "data-policy")]
            cleanup_engine: None,
        };
        Ok((
            filesystem,
            recovered_generation,
            pending_device_removal_recovery,
        ))
    }

    pub fn open_with_capacity(
        root: impl AsRef<Path>,
        options: StoreOptions,
        content_capacity_bytes: u64,
    ) -> Result<Self> {
        Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy {
                    content_capacity_bytes,
                    ..LocalStorageAllocatorPolicy::default()
                },
                root_authentication_key: default_root_authentication_key()?,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
    }

    pub fn open_with_capacity_and_root_authentication_key(
        root: impl AsRef<Path>,
        options: StoreOptions,
        content_capacity_bytes: u64,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<Self> {
        Self::open_with_allocator_policy_and_root_authentication_key(
            root,
            LocalFileSystemOpenConfig {
                options,
                allocator_policy: LocalStorageAllocatorPolicy {
                    content_capacity_bytes,
                    ..LocalStorageAllocatorPolicy::default()
                },
                root_authentication_key,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        )
    }

    /// Open the filesystem with quorum write replicas.
    ///
    /// The primary store is at `root`. Additional replicas are opened
    /// from `quorum_config`. Writes are fanned out across all healthy
    /// replicas; reads fall back to replicas when the primary misses.
    ///
    /// When the quorum store fails to open (e.g., insufficient replicas),
    /// the filesystem still opens in single-store mode with `quorum_store`
    /// set to `None`.
    #[cfg(feature = "quorum-write")]
    pub fn open_with_quorum(
        root: impl AsRef<Path>,
        options: StoreOptions,
        quorum_config: QuorumConfig,
    ) -> Result<Self> {
        let mut fs = Self::open_with_options(root, options)?;
        match QuorumObjectStore::open(quorum_config) {
            Ok(qs) => {
                fs.quorum_store = Some(qs);
            }
            Err(e) => {
                eprintln!("quorum store open failed: {e}; operating in single-store mode");
            }
        }
        Ok(fs)
    }

    pub fn probe_recovery(
        root: impl AsRef<Path>,
        options: StoreOptions,
    ) -> Result<RecoveryProbeReport> {
        Self::probe_recovery_with_root_authentication_key(
            root,
            options,
            default_root_authentication_key()?,
        )
    }

    pub fn probe_recovery_with_root_authentication_key(
        root: impl AsRef<Path>,
        options: StoreOptions,
        root_authentication_key: RootAuthenticationKey,
    ) -> Result<RecoveryProbeReport> {
        let mut store = Self::default_development_pool(root.as_ref(), &options, None, None)?;
        let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
            &mut store,
            tidefs_pool_runtime::ROOT_DATASET_ID,
            root_authentication_key,
            RecoveryPolicy::default(),
        );
        authority.recovery_probe_report()
    }

    pub fn recovery_probe_report(&mut self) -> Result<RecoveryProbeReport> {
        let root_authentication_key = self.filesystem.root_authentication_key;
        let recovery_policy = self.filesystem.recovery_policy;
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        if dataset_id != tidefs_pool_runtime::ROOT_DATASET_ID {
            return recovery_probe_canonical_dataset(
                &mut self.store,
                dataset_id,
                root_authentication_key,
            );
        }
        let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
            self.store.pool_mut(),
            dataset_id,
            root_authentication_key,
            recovery_policy,
        );
        authority.recovery_probe_report()
    }

    pub fn root(&self) -> &Path {
        self.store.pool().root()
    }

    pub fn segments_dir(&self) -> &Path {
        self.store.pool().segments_dir()
    }

    fn mounted_raw_store_diagnostics(&self) -> MountedRawStoreDiagnostics<'_> {
        MountedRawStoreDiagnostics {
            store: self.store.pool().raw_primary_store(),
            keyspace: self.object_keyspace(),
        }
    }

    /// Read the persisted dataset-space counters for a dataset without exposing
    /// the mounted filesystem's lower raw object store.
    pub fn dataset_space_usage(&self, dataset_id: [u8; 16]) -> Option<DatasetSpaceUsage> {
        self.mounted_raw_store_diagnostics()
            .dataset_space_usage(dataset_id)
    }

    /// Diagnostic checksum-tree projection for mounted validation callers.
    ///
    /// This intentionally answers only whether the file's current content
    /// checksum tree can be rebuilt and verified. It does not expose raw
    /// object-store keys, payloads, or store handles to mounted callers.
    pub fn verify_file_checksum_tree_for_diagnostic(
        &self,
        path: impl AsRef<str>,
        block_size: usize,
    ) -> Result<Option<bool>> {
        let record = self.stat(path)?;
        self.mounted_raw_store_diagnostics()
            .verify_file_checksum_tree(&record, block_size)
    }

    /// Diagnostic current receipt-backed content-object presence projection.
    ///
    /// This intentionally answers only whether the file's current
    /// `(inode_id, data_version)` content object can be read through one
    /// strict current Pool placement receipt. It does not expose object-store
    /// keys, payloads, receipts, or store handles to mounted callers.
    pub fn current_content_object_exists_for_diagnostic(
        &self,
        path: impl AsRef<str>,
    ) -> Result<bool> {
        let record = self.stat(path)?;
        let key = self
            .object_keyspace()
            .content(record.inode_id, record.data_version);
        Ok(self
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, key)?
            .is_some())
    }

    /// Return the committed root pointer from the transaction-group manager
    /// without exposing the raw object store to the caller.
    ///
    /// This projection exists so mounted diagnostic callers (including the
    /// POSIX committed-root validation path) can read the committed root
    /// without reintroducing a raw-store accessor.
    pub fn committed_root_pointer(&self) -> RootPointer {
        self.mounted_raw_store_diagnostics()
            .committed_root_pointer()
    }

    /// Diagnostic suspect-log statistics without exposing the raw object store.
    pub fn suspect_log_stats(&self) -> SuspectLogStats {
        self.mounted_raw_store_diagnostics().suspect_log_stats()
    }

    /// Scan current committed mounted content through this owner's Pool.
    ///
    /// The pass uses the filesystem's live inode state, dataset keyspace, and
    /// current Pool placement receipts. It is deliberately read-only: it does
    /// not schedule repair work, mutate the suspect log, or write replacement
    /// content.
    pub(crate) fn scrub_mounted_content(&self) -> Result<crate::scrub::ScrubReport> {
        crate::scrub::scrub_inodes_on_worker_lane(
            self.store.pool(),
            &self.filesystem.state.inodes,
            self.object_keyspace(),
            Some(&self.scrub_workers),
        )
    }

    #[cfg(test)]
    pub(crate) fn transaction_superblock_exists_for_test(&self, transaction_id: u64) -> bool {
        self.mounted_raw_store_diagnostics()
            .contains_transaction_superblock(transaction_id)
    }

    #[cfg(test)]
    pub(crate) fn scrub_mounted_content_for_test(&self) -> Result<crate::scrub::ScrubReport> {
        self.mounted_raw_store_diagnostics()
            .scrub_mounted_content(&self.filesystem.state.inodes)
    }

    #[cfg(test)]
    pub(crate) fn scrub_mounted_content_records_for_test(
        &self,
        inodes: &BTreeMap<InodeId, InodeRecord>,
    ) -> Result<crate::scrub::ScrubReport> {
        self.mounted_raw_store_diagnostics()
            .scrub_mounted_content(inodes)
    }

    #[cfg(test)]
    pub(crate) fn scrub_content_chunk_for_test(
        &self,
        record: &InodeRecord,
        chunk_ref: &crate::records::ContentChunkRef,
    ) -> crate::scrub::ScrubBlockOutcome {
        self.mounted_raw_store_diagnostics()
            .scrub_content_chunk(record, chunk_ref)
    }

    #[cfg(test)]
    pub(crate) fn chunked_content_receipt_generations_for_test(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
    ) -> Result<Option<Vec<u64>>> {
        let layout = self.read_committed_content_layout(inode_id, record)?;
        let ContentLayout::Chunked(manifest) = layout else {
            return Ok(None);
        };
        Ok(Some(
            manifest
                .chunks
                .iter()
                .filter(|chunk| !chunk.is_hole())
                .map(|chunk| chunk.placement_receipt_generation)
                .collect(),
        ))
    }

    #[allow(dead_code)] // INTENT: kept for planned architecture; callers in test modules or pending wiring into FUSE dispatch
    pub(crate) fn inode_records(&self) -> &BTreeMap<InodeId, InodeRecord> {
        &self.filesystem.state.inodes
    }

    /// Return a metadata fallback authority for mounted inode/directory reads.
    ///
    /// When an inode or directory record is not in the in-memory cache, this
    /// authority provides a raw-store handle whose
    /// [`MountedMetadataFallbackTransformMode`] records that these reads are
    /// raw-only metadata in the current fail-closed transform mode. Device-level
    /// compression/encryption claims remain blocked while this path is used for
    /// mounted metadata reads.
    pub(crate) fn mounted_metadata_fallback_authority(
        &self,
    ) -> MountedMetadataFallbackAuthority<'_> {
        MountedMetadataFallbackAuthority::raw_metadata_only(
            self.store.pool().raw_primary_store(),
            self.object_keyspace(),
        )
    }

    pub fn recovery_audit(&mut self) -> Result<RecoveryAuditReport> {
        let root_authentication_key = self.filesystem.root_authentication_key;
        let recovery_policy = self.filesystem.recovery_policy;
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        if dataset_id != tidefs_pool_runtime::ROOT_DATASET_ID {
            return audit_recovery_canonical_dataset(
                &mut self.store,
                dataset_id,
                root_authentication_key,
            );
        }
        let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
            self.store.pool_mut(),
            dataset_id,
            root_authentication_key,
            recovery_policy,
        );
        authority.recovery_audit()
    }

    /// Audit committed roots through current Pool placement authority.
    ///
    /// This is an internal correctness gate for mounted operations that make
    /// authorization decisions from root contents. Public recovery diagnostics
    /// intentionally retain their raw repair-store scope until #2377.
    #[cfg(feature = "replication-io")]
    pub(crate) fn recovery_audit_pool_authority(&mut self) -> Result<RecoveryAuditReport> {
        let id = DatasetId::from_bytes(self.mounted_dataset_id());
        let mut report = audit_recovery_canonical_dataset(
            &mut self.store,
            id,
            self.filesystem.root_authentication_key,
        )?;
        report.valid_committed_roots =
            roots_with_snapshot_roots(report.valid_committed_roots, &self.filesystem.state);
        Ok(report)
    }

    pub fn online_verifier_report(&mut self) -> Result<OnlineVerifierReport> {
        let root_authentication_key = self.filesystem.root_authentication_key;
        let recovery_policy = self.filesystem.recovery_policy;
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        if dataset_id != tidefs_pool_runtime::ROOT_DATASET_ID {
            self.ensure_snapshot_authority_consistent()?;
            return verify_online_canonical_dataset(
                &mut self.store,
                dataset_id,
                root_authentication_key,
            );
        }
        let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
            self.store.pool_mut(),
            dataset_id,
            root_authentication_key,
            recovery_policy,
        );
        authority.online_verifier_report()
    }

    /// Verify the mounted canonical dataset through current Pool authority.
    ///
    /// Unlike [`Self::online_verifier_report`], this does not inspect the
    /// non-canonical raw root-slot history used by recovery diagnostics. It
    /// authenticates the selected typed dataset root, transaction manifest,
    /// snapshots, and receipt-backed content without attempting repair.
    pub fn canonical_dataset_online_verifier_report(&mut self) -> Result<OnlineVerifierReport> {
        let root_authentication_key = self.filesystem.root_authentication_key;
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        verify_online_canonical_dataset(&mut self.store, dataset_id, root_authentication_key)
    }

    pub fn root_retention_plan(
        &mut self,
        policy: RootRetentionPolicy,
    ) -> Result<RootRetentionPlan> {
        self.ensure_snapshot_authority_consistent()?;
        let current_root = self.selected_committed_root_summary()?;
        let root_authentication_key = self.filesystem.root_authentication_key;
        let recovery_policy = self.filesystem.recovery_policy;
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
            self.store.pool_mut(),
            dataset_id,
            root_authentication_key,
            recovery_policy,
        );
        let plan = authority.root_retention_plan(policy)?;
        drop(authority);
        extend_root_retention_plan_with_canonical_roots(
            &mut self.store,
            plan,
            &current_root,
            &self.filesystem.state,
            root_authentication_key,
        )
    }

    pub fn safe_root_retention_plan(&mut self) -> Result<RootRetentionPlan> {
        self.root_retention_plan(RootRetentionPolicy::safe_default())
    }

    fn pending_reclaim_queue_publication(&self) -> Result<Option<reclaim_persistence::PendingQueue>> {
        reclaim_persistence::pending(
            &self.store,
            self.object_keyspace(),
            &self.filesystem.reclaim_queue.lock().unwrap(),
        )
    }

    /// Persist the exact mounted reclaim queue through current Pool receipt
    /// authority. The encoded queue is compared before writing so ordinary
    /// commits do not manufacture replacement placements for unchanged state.
    ///
    /// When `durability_required` is true, `sync_all` runs even if the queue
    /// bytes were already current. Reclaim uses that mode to order redirect
    /// deletion/refcount handoff before completed original entries disappear.
    fn persist_local_reclaim_queue(&mut self, durability_required: bool) -> Result<bool> {
        let pending = self.pending_reclaim_queue_publication()?;
        let changed = pending.is_some();
        if let Some(pending) = pending {
            let keyspace = self.object_keyspace();
            if let Err(error) = pending.persist(&mut self.store, keyspace) {
                if self.store.publication_requires_reopen() {
                    self.arm_mutation_reopen_fence();
                }
                return Err(error);
            }
        }
        if durability_required {
            self.store.pool_mut().sync_all()?;
        }
        Ok(changed)
    }

    /// Record reclaim deltas for freed content objects into the shared
    /// reclaim queue for deferred background processing.  Called by file
    /// operations (unlink, truncate, rename-overwrite) when content is
    /// destroyed or shrunk.
    ///
    /// The delta is O(1) at mutation time — just a B+tree insert.
    /// The `tick_background_services()` Duty 2 drains the queue under per-tick budget.
    ///
    /// # Key authority (fixed #5959)
    ///
    /// Uses the strict Pool-readable content manifest to retain each chunk
    /// reference's own data version. Receipt uncertainty queues only the exact
    /// current manifest keys and deliberately retains unprovable chunk work.
    ///
    /// For full-inode deletion (nlink reaches 0), also inserts per-chunk
    /// keys via `content_chunk_object_key_for_version()`.
    fn record_reclaim_delta(&mut self, inode_id: InodeId, _freed_bytes: u64) {
        let record = self.filesystem.state.inodes.get(&inode_id).cloned();
        if record
            .as_ref()
            .is_some_and(|record| record.nlink == 0 && record.size == 0)
        {
            return;
        }
        let Some(record) = record else {
            return;
        };
        let include_chunks = record.nlink == 0;
        let entries = match inode_content_reclaim_entries(
            self.store.pool(),
            &record,
            include_chunks,
            self.object_keyspace(),
        ) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!(
                    "reclaim: inode {} chunk authority is uncertain; retaining unprovable chunk work: {error}",
                    inode_id.get()
                );
                [record.data_version, 0]
                    .into_iter()
                    .map(|version| {
                        let key = self.object_keyspace().content(inode_id, version);
                        ReclaimQueueEntry::new(
                            ReclaimObjectKey(*key.as_bytes()),
                            -1,
                            ReclaimQueueFamily::Extent,
                        )
                    })
                    .collect()
            }
        };
        let mut rq = self.filesystem.reclaim_queue.lock().unwrap();
        for entry in entries {
            rq.insert(entry);
        }
    }

    /// Record an inode tombstone in the reclaim queue when an inode's
    /// link count reaches zero and it is fully removed.
    ///
    /// The inode tombstone (family [`ReclaimQueueFamily::InodeTombstone`]) signals
    /// the reclaim processor to compact the dead inode's metadata records
    /// (inode table slot, extent map, directory entries).  The content
    /// extent freed is covered independently by [`record_reclaim_delta`].
    ///
    /// # Key authority (fixed #5959)
    ///
    /// Uses `inode_object_key()` for the tombstone to match the actual
    /// inode-table object key, replacing the previous inode_id-prefix
    /// derivation that did not match any store object.
    fn record_inode_tombstone(&self, inode_id: InodeId) {
        let inode_key = self.object_keyspace().inode(inode_id);
        let object_key = ReclaimObjectKey(*inode_key.as_bytes());
        let entry = ReclaimQueueEntry::new(
            object_key,
            -1, // tombstone delta is always -1 (one dead inode)
            ReclaimQueueFamily::InodeTombstone,
        );
        self.filesystem.reclaim_queue.lock().unwrap().insert(entry);
    }

    fn hard_link_public_error(err: FileSystemError) -> FileSystemError {
        match err {
            FileSystemError::Unsupported {
                operation: "link",
                reason,
            } => FileSystemError::Unsupported {
                operation: "hard link",
                reason,
            },
            err => err,
        }
    }

    fn rename_exchange_public_error(err: FileSystemError) -> FileSystemError {
        match err {
            FileSystemError::Unsupported {
                operation: "renameat2",
                reason,
            } => FileSystemError::Unsupported {
                operation: "rename_exchange",
                reason,
            },
            err => err,
        }
    }

    /// Admit a short-lived namespace mutation before recording its intent.
    /// A saturated own deferred group can release its dirty permits through
    /// the normal root commit. Do not roll back earlier accepted writes if
    /// that commit fails; the new namespace mutation has not started yet.
    fn admit_namespace_mutation(&mut self) -> Result<LocalAdmissionPermit> {
        match self
            .filesystem
            .write_admission
            .try_admit_metadata_mutation()
        {
            Err(LocalAdmissionError::PermitHardCap { .. })
                if !self.filesystem.in_transaction
                    && !self.filesystem.pending_permits.is_empty() =>
            {
                self.do_commit()?;
                Ok(self
                    .filesystem
                    .write_admission
                    .try_admit_metadata_mutation()?)
            }
            result => Ok(result?),
        }
    }

    fn begin_namespace_mutation(
        &mut self,
        operation: &'static str,
        permit: &mut Option<LocalAdmissionPermit>,
    ) -> Result<()> {
        if let Err(error) = self.begin_mutation(operation) {
            self.release_optional_metadata_admission_permit(permit.take())?;
            return Err(error);
        }
        Ok(())
    }

    fn release_metadata_admission_permit(&mut self, permit: LocalAdmissionPermit) -> Result<()> {
        self.filesystem
            .write_admission
            .release(permit)
            .map(|_| ())
            .map_err(FileSystemError::from)
    }

    fn release_optional_metadata_admission_permit(
        &mut self,
        permit: Option<LocalAdmissionPermit>,
    ) -> Result<()> {
        if let Some(permit) = permit {
            self.release_metadata_admission_permit(permit)?;
        }
        Ok(())
    }

    fn rollback_mutation_delta_and_release_metadata_permit(
        &mut self,
        permit: &mut Option<LocalAdmissionPermit>,
    ) -> Result<()> {
        self.rollback_mutation_delta();
        self.release_optional_metadata_admission_permit(permit.take())
    }

    /// Create an unnamed regular file directly in mounted inode authority.
    ///
    /// The file starts with `nlink == 0` and a derivative orphan-index entry,
    /// so all handle I/O immediately uses the same Pool-backed inode/content
    /// path as named files. Linking publishes this inode into a directory;
    /// last close finalizes it through [`finalize_orphan_inode`].
    pub(crate) fn create_unlinked_regular_file(
        &mut self,
        parent_id: InodeId,
        mode: u32,
        uid: u32,
        gid: u32,
        xattrs: BTreeMap<Vec<u8>, Vec<u8>>,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("create unnamed mounted regular file")?;
        let parent = self.inode(parent_id)?;
        if !parent.is_directory() {
            return Err(FileSystemError::NotDirectory {
                path: format!("inode:{}", parent_id.get()),
            });
        }

        let inode_ancestors = self.quota_ancestors_for_parent(parent_id);
        let inode_bytes = crate::quota::allocation_grains_for_len(0);
        let decision = self.filesystem.state.quota_table.check_delta(
            &inode_ancestors,
            inode_bytes,
            1,
            self.pool_free_bytes_for_quota(),
        );
        if decision.is_refusal() {
            return Err(FileSystemError::from(decision));
        }
        self.ensure_inode_capacity_for_new_inode()?;

        let mut orphan_md_permit = Some(self.admit_namespace_mutation()?);
        self.begin_namespace_mutation(
            "create unnamed mounted regular file",
            &mut orphan_md_permit,
        )?;
        if !self.filesystem.state.inodes.contains_key(&parent_id) {
            let release_result =
                self.release_optional_metadata_admission_permit(orphan_md_permit.take());
            self.rollback_mutation_delta();
            release_result?;
            return Err(FileSystemError::NotFound {
                path: format!("inode:{}", parent_id.get()),
            });
        }

        let tick = self.bump_generation();
        let inode_id = self.allocate_inode_id();
        let record = InodeRecord {
            rdev: 0,
            inode_id,
            generation: Generation::new(tick),
            facets: NodeKind::File.to_facets(),
            mode,
            uid,
            gid,
            nlink: 0,
            size: 0,
            data_version: tick,
            metadata_version: tick,
            posix_time: crate::types::PosixTimeRecord::now(),
            xattrs,
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        };
        self.filesystem
            .orphan_index
            .lock()
            .unwrap()
            .insert(inode_id.get());
        self.release_metadata_admission_permit(orphan_md_permit.take().ok_or(
            FileSystemError::CorruptState {
                reason: "missing unnamed-file orphan metadata admission permit",
            },
        )?)?;
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, record.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        let record = self.commit_mutation(record)?;
        self.filesystem
            .state
            .quota_table
            .apply_delta(&inode_ancestors, inode_bytes, 1);
        Ok(record)
    }

    /// Rebuild missing orphan-index entries from the committed inode state.
    /// The index accelerates cleanup; `nlink == 0` in the selected root is the
    /// reachability authority and therefore survives a crash between root and
    /// auxiliary-index publication.
    fn reconcile_zero_link_orphans(&mut self) -> usize {
        let zero_link_records = self
            .state
            .inodes
            .values()
            .filter(|record| record.nlink == 0)
            .cloned()
            .collect::<Vec<_>>();
        let mut index = self.filesystem.orphan_index.lock().unwrap();
        let mut inserted = 0;
        for record in zero_link_records {
            if index.contains(record.inode_id.get()) {
                continue;
            }
            inserted += usize::from(index.insert(record.inode_id.get()));
        }
        inserted
    }

    /// Queue retirement of a derivative orphan marker after canonical inode
    /// and namespace state no longer classify the inode as zero-link.
    fn queue_orphan_marker_retirement(&self, inode_id: InodeId) -> Result<bool> {
        self.ensure_mutation_allowed("queue orphan-marker retirement")?;
        let raw_inode_id = inode_id.get();
        if !self
            .filesystem
            .orphan_index
            .lock()
            .unwrap()
            .contains(raw_inode_id)
        {
            return Ok(false);
        }

        let mut pending = self.filesystem.pending_orphan_deletions.lock().unwrap();
        if pending.contains(&raw_inode_id) {
            return Ok(false);
        }
        pending.push(raw_inode_id);
        Ok(true)
    }

    /// Return the current local orphan/reclaim queue depth snapshot.
    pub fn reclaim_stats(&self) -> ReclaimStats {
        ReclaimStats {
            orphan_index_entries: self.filesystem.orphan_index.lock().unwrap().len(),
            reclaim_queue_entries: self.filesystem.reclaim_queue.lock().unwrap().len(),
            pending_orphan_deletions: self
                .filesystem
                .pending_orphan_deletions
                .lock()
                .unwrap()
                .len(),
            total_reclaim_drains: self.filesystem.total_reclaim_drains,
            total_reclaim_entries_drained: self.filesystem.total_reclaim_entries_drained,
        }
    }

    /// Return the latest online defrag counters published by the background job.
    #[cfg(feature = "data-policy")]
    pub fn online_defrag_stats(&self) -> Option<DefragStats> {
        self.filesystem
            .online_defrag_stats
            .as_ref()
            .and_then(|stats| stats.lock().ok().map(|stats| stats.clone()))
    }

    /// Mutate the page cache without exposing a guard that can escape the
    /// mounted mutation fence.
    pub fn with_page_cache_mut<T>(&self, mutate: impl FnOnce(&mut PageCache) -> T) -> Result<T> {
        self.ensure_mutation_allowed("mutate mounted page cache")?;
        let mut cache = self.filesystem.page_cache.borrow_mut();
        Ok(mutate(&mut cache))
    }

    /// Return the current local B+tree reclaim queue depth.
    /// This is the front-end queue that `record_reclaim_delta` feeds during
    /// file mutations. `drain_local_reclaim_queue_into_store` completes
    /// already-absent entries or hands present objects to `Pool::delete()`.
    /// Receipt-bound physical reclaim remains a separate lower queue.
    pub fn reclaim_queue_depth(&self) -> usize {
        self.filesystem.reclaim_queue.lock().unwrap().len()
    }

    /// The local FUSE daemon drives bounded reclaim when idle. Other callers
    /// keep the synchronous maintenance path.
    pub fn enable_idle_reclaim(&mut self) {
        self.idle_reclaim = true;
    }

    pub fn has_idle_reclaim_work(&self) -> bool {
        self.idle_reclaim
            && self.filesystem.idle_reclaim_error.is_none()
            && (self.reclaim_queue_depth() != 0
                || self.store.pool().has_raw_online_checkpoint_work())
            && self
                .store
                .pool()
                .has_data_placement_width()
                .is_ok_and(|ready| ready)
            && self.mounted_mutation_quiescence_failure().is_none()
    }

    /// Advance the authenticated protection plan or hand off a small batch.
    /// A failed durable handoff must remain visible to mutations and export.
    pub fn drain_idle_reclaim(&mut self, max_items: usize) -> Result<usize> {
        Ok(self
            .idle_reclaim_slice(max_items, 256, Duration::from_millis(10))?
            .entries_drained)
    }

    pub fn idle_reclaim_slice(
        &mut self,
        max_items: usize,
        max_checks: usize,
        max_check_time: Duration,
    ) -> Result<IdleReclaimSlice> {
        self.idle_reclaim_slice_with_barrier(max_items, max_checks, max_checks, max_check_time, || {})
    }

    fn idle_reclaim_slice_with_barrier(
        &mut self,
        max_items: usize,
        max_checks: usize,
        max_visits: usize,
        max_check_time: Duration,
        mut before_mutation: impl FnMut(),
    ) -> Result<IdleReclaimSlice> {
        if max_items == 0 || !self.has_idle_reclaim_work() {
            return Ok(IdleReclaimSlice::default());
        }
        // A compatibility root ring has independent publication authority.
        // Leave those durable obligations to the existing synchronous path
        // at commit/pressure/export instead of scanning that ring on idle.
        if has_raw_reclaim_fallback_roots(self.store.pool()) {
            self.filesystem.idle_reclaim_preparation = None;
            self.filesystem.idle_reclaim_protection = None;
            self.filesystem.idle_reclaim_evidence.clear();
            return Ok(IdleReclaimSlice::default());
        }
        let checkpoint_due = self.store.pool().has_raw_online_checkpoint_work();
        let singleton = self.store.pool().has_single_raw_checkpoint_inventory();
        let generation = self.store.generation();
        let queue_pending = self.reclaim_queue_depth() != 0;
        let authority = self
            .filesystem
            .idle_reclaim_protection
            .as_ref()
            .filter(|plan| plan.pool_generation == generation)
            .map(|plan| Arc::clone(&plan.keys));
        if !(queue_pending && self.filesystem.idle_reclaim_turn_owed)
            && checkpoint_due
            && (authority.is_some() || !singleton || !queue_pending)
        {
            let keyspace = self.object_keyspace();
            let queue_key = keyspace.scope(filesystem_reclaim_queue_object_key());
            let mut candidates = Vec::new();
            let mut extent_candidates = BTreeSet::new();
            if singleton {
                if let Some(protected) = &authority {
                    let mut entries = self.filesystem.reclaim_queue.lock().unwrap().dequeue_batch(
                        self.filesystem.checkpoint_reclaim_cursor.as_ref(),
                        LOCAL_RECLAIM_BATCH,
                    );
                    if entries.is_empty() && self.filesystem.checkpoint_reclaim_cursor.is_some() {
                        entries = self
                            .filesystem
                            .reclaim_queue
                            .lock()
                            .unwrap()
                            .dequeue_batch(None, LOCAL_RECLAIM_BATCH);
                    }
                    self.filesystem.checkpoint_reclaim_cursor = entries.last().map(|(key, _)| *key);
                    for (id, entry) in entries {
                        let key = ObjectKey::from_bytes(id.0);
                        if protected.contains(&key) {
                            continue;
                        }
                        match entry.family {
                            ReclaimQueueFamily::FilesystemMetadata => candidates.push(key),
                            ReclaimQueueFamily::Extent => {
                                candidates.push(key);
                                extent_candidates.insert(key);
                            }
                            _ => continue,
                        }
                    }
                }
            }
            before_mutation();
            match self
                .store
                .pool_mut()
                .checkpoint_one_raw_member_online_with_retirement(
                    Some(queue_key),
                    &candidates,
                    |key, bytes| {
                        // A redirect still needs the ordered dedup handoff.
                        !extent_candidates.contains(&key) || !encoding::is_dedup_redirect(bytes)
                    },
                )
            {
                Ok((checkpoint_bytes, retired)) if checkpoint_bytes != 0 => {
                    let drained = retired.len();
                    if drained != 0 {
                        // Selector is durable; the old queue is harmless on retry.
                        let keys: BTreeSet<_> = retired
                            .into_iter()
                            .map(|key| ReclaimObjectKey(*key.as_bytes()))
                            .collect();
                        self.filesystem.reclaim_queue.lock().unwrap().delete_batch(&keys)
                            .map_err(|_| FileSystemError::CorruptState {
                                reason: "mounted filesystem reclaim queue failed to rebuild after checkpoint",
                            })?;
                    }
                    // Even when the inventory batch made progress, a redirect
                    // may still need the separate ordered handoff.
                    self.filesystem.idle_reclaim_turn_owed = self.reclaim_queue_depth() != 0;
                    return Ok(IdleReclaimSlice {
                        checkpoint_bytes,
                        entries_drained: drained,
                        ..IdleReclaimSlice::default()
                    });
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("background-reclaim: mounted checkpoint requires reopen: {error}");
                    self.filesystem.idle_reclaim_error = Some(error.into());
                    self.arm_mutation_reopen_fence();
                    return Err(FileSystemError::MutationRequiresReopen {
                        operation: "checkpoint mounted raw member",
                    });
                }
            }
        }
        if !queue_pending {
            self.filesystem.idle_reclaim_turn_owed = false;
            return Ok(IdleReclaimSlice::default());
        }
        let pool_generation = generation;
        if let Some(protection) = &self.filesystem.idle_reclaim_protection {
            if protection.pool_generation == pool_generation {
                self.filesystem.idle_reclaim_turn_owed = false;
                let keys = Arc::clone(&protection.keys);
                before_mutation();
                return match self.drain_local_reclaim_queue_with_limit(max_items, true, Some(&keys))
                {
                    Ok(stats) => Ok(IdleReclaimSlice {
                        entries_drained: stats.entries_drained,
                        ..IdleReclaimSlice::default()
                    }),
                    Err(error) => {
                        eprintln!("background-reclaim: mounted reclaim requires reopen: {error}");
                        self.filesystem.idle_reclaim_error = Some(error);
                        self.arm_mutation_reopen_fence();
                        Err(FileSystemError::MutationRequiresReopen {
                            operation: "drain mounted reclaim queue",
                        })
                    }
                };
            }
        }
        self.filesystem.idle_reclaim_protection = None;
        match self.advance_idle_reclaim_protection(
            pool_generation, max_checks, max_visits, max_check_time,
        ) {
            Ok(entries_checked) => Ok(IdleReclaimSlice {
                entries_checked,
                preparing: true,
                ..IdleReclaimSlice::default()
            }),
            Err(error) => {
                // No partial result is authoritative. Do not lose or mutate
                // a queued obligation when a protected read is uncertain.
                self.filesystem.idle_reclaim_preparation = None;
                self.filesystem.idle_reclaim_evidence.clear();
                self.filesystem.idle_reclaim_turn_owed = false;
                eprintln!("background-reclaim: root protection is uncertain; keeping obligations pending: {error}");
                Ok(IdleReclaimSlice::default())
            }
        }
    }

    /// Collect object keys referenced by every currently mountable root-ring
    /// fallback and by recursively retained live snapshot/clone roots.
    /// Uncertainty is terminal for this read-only preflight so background
    /// reclaim leaves the exact local queue entries pending.
    fn collect_reclaim_protected_content_keys(&mut self) -> Result<HashSet<ObjectKey>> {
        self.ensure_snapshot_authority_consistent()?;
        let current_root = self.selected_committed_root_summary()?;
        Ok(reclaim_protected_content_keys_pool(
            self.store.pool_mut(),
            self.filesystem.root_authentication_key,
            &current_root,
            &self.filesystem.state,
        )?
        .into_iter()
        .collect())
    }

    fn collect_canonical_reclaim_protected_keys(&mut self) -> Result<HashSet<ObjectKey>> {
        let keyspace = self.object_keyspace();
        let result = self.canonical_reclaim_roots().and_then(|roots| {
            recovery::collect_canonical_reclaim_keys(
                self.store.pool(),
                keyspace,
                &roots,
                self.filesystem.root_authentication_key,
                &mut self.filesystem.idle_reclaim_evidence,
            )
        });
        if result.is_err() {
            self.filesystem.idle_reclaim_evidence.clear();
        }
        result
    }

    fn canonical_reclaim_roots(&mut self) -> Result<Vec<CommittedRootSummary>> {
        self.ensure_snapshot_authority_consistent()?;
        let current = self.selected_committed_root_summary()?;
        let mut retained = recovery::snapshot_retained_roots(&self.filesystem.state);
        retained.retain(|root| root != &current);
        retained.push(current);
        Ok(retained)
    }

    fn advance_idle_reclaim_protection(
        &mut self,
        pool_generation: u64,
        max_checks: usize,
        max_visits: usize,
        max_check_time: Duration,
    ) -> Result<usize> {
        if self
            .filesystem
            .idle_reclaim_preparation
            .as_ref()
            .is_none_or(|plan| plan.pool_generation != pool_generation)
        {
            let retained = self.canonical_reclaim_roots()?;
            // PoolRuntime owns these references, including snapshot sources;
            // the filesystem walks their signed manifest descendants below.
            let keys = if checkpoint_retirement_enabled(self.store.pool()) {
                self.store.filesystem_semantic_root_keys(self.object_keyspace().dataset_id())?
                    .into_iter().collect()
            } else {
                HashSet::new()
            };
            self.filesystem.idle_reclaim_preparation = Some(IdleReclaimPreparation {
                pool_generation,
                roots: retained.into_iter(),
                current_walk: None,
                keys,
            });
        }
        let keyspace = self.object_keyspace();
        let plan = self
            .filesystem
            .idle_reclaim_preparation
            .as_mut()
            .expect("created above");
        if plan.current_walk.is_none() {
            if let Some(root) = plan.roots.next() {
                // One signed manifest is the admission unit. Its paged
                // authentication and decode are separate from object visits.
                plan.current_walk = Some(recovery::CanonicalReclaimWalk::begin(
                    self.store.pool(),
                    keyspace,
                    &root,
                    self.filesystem.root_authentication_key,
                    &mut plan.keys,
                )?);
            } else {
                let plan = self
                    .filesystem
                    .idle_reclaim_preparation
                    .take()
                    .expect("created above");
                self.filesystem.idle_reclaim_protection = Some(IdleReclaimProtection {
                    pool_generation,
                    keys: Arc::new(plan.keys),
                });
            }
            return Ok(0);
        }
        let start = Instant::now();
        let walk = plan.current_walk.as_mut().expect("opened above");
        let mut checked = 0;
        let mut visits = 0;
        while checked < max_checks
            && visits < max_visits
            && start.elapsed() < max_check_time
        {
            match walk.advance(
                self.store.pool(),
                &mut plan.keys,
                &mut self.filesystem.idle_reclaim_evidence,
            )? {
                None => {
                    plan.current_walk = None;
                    break;
                }
                Some(read) => {
                    checked += usize::from(read);
                    visits += 1;
                }
            }
        }
        Ok(visits)
    }

    /// Drain entries from the local B+tree reclaim queue and hand them off
    /// to the object-store reclaim queues via `Pool::delete()`.
    ///
    /// An entry leaves the local queue only after strict preflight proves that
    /// its object is already absent or `Pool::delete()` completes the logical
    /// handoff. A committed Pool deletion hides the selected receipt generation
    /// immediately; exact receipt and physical-target cleanup may remain
    /// replayable afterward. Removed targets enter the lower receipt-bound
    /// queue, and physical segment freeing still requires committed clearance
    /// evidence.
    ///
    /// Budget: at most 1024 entries per call, matching the object-store
    /// reclaim consumer's normal batch size and the background-service
    /// DEFAULT_TICK item budget.
    pub fn drain_local_reclaim_queue_into_store(&mut self) -> Result<ReclaimDrainStats> {
        self.drain_local_reclaim_queue_with_limit(LOCAL_RECLAIM_BATCH, false, None)
    }

    fn drain_local_reclaim_queue_with_limit(
        &mut self,
        limit: usize,
        rotate: bool,
        idle_protection: Option<&HashSet<ObjectKey>>,
    ) -> Result<ReclaimDrainStats> {
        self.ensure_mutation_allowed("drain local reclaim queue")?;

        // Make every current obligation durable before any logical deletion.
        // Receipt-authority preflight below is read-only; entries without
        // exact current authority stay in this queue for a later cycle.
        if self.filesystem.reclaim_queue.lock().unwrap().is_empty() {
            return Ok(ReclaimDrainStats { entries_drained: 0 });
        }
        self.persist_local_reclaim_queue(true)?;

        // Protect every root the mounted recovery/retention authority can
        // select, including recursively retained snapshot and clone roots.
        let synchronous_protection;
        let protected_keys = if let Some(keys) = idle_protection {
            keys
        } else {
            // The mounted commit's rotating handoff can use the same exact
            // receipt witnesses as the idle walk. Explicit drains still do
            // a full cold check, including any legacy fallback roots.
            let result = if rotate && canonical_reclaim_evidence_enabled(self.store.pool()) {
                self.collect_canonical_reclaim_protected_keys()
            } else {
                self.collect_reclaim_protected_content_keys()
            };
            synchronous_protection = match result {
                Ok(keys) => keys,
                Err(error) => {
                    eprintln!("background-services: root reclaim protection is uncertain; keeping local entries pending: {error}");
                    return Ok(ReclaimDrainStats { entries_drained: 0 });
                }
            };
            &synchronous_protection
        };

        let batch = {
            let q = self.filesystem.reclaim_queue.lock().unwrap();
            let limit = limit.min(LOCAL_RECLAIM_BATCH);
            let after = if rotate {
                self.filesystem.mounted_reclaim_cursor.as_ref()
            } else {
                None
            };
            let ordinary = |entry: &ReclaimQueueEntry| entry.family != ReclaimQueueFamily::FilesystemMetadata;
            let mut batch = q.dequeue_batch_matching(after, limit, ordinary);
            if after.is_some() && batch.is_empty() {
                batch = q.dequeue_batch_matching(None, limit, ordinary);
            }
            batch
        };
        if rotate {
            // Mounted slices share a cursor so protected keys near the head
            // cannot indefinitely hide eligible keys later in the queue.
            self.filesystem.mounted_reclaim_cursor = batch.last().map(|(key, _)| *key);
        }
        let mut entries_drained = 0;

        // A mounted singleton can retry plain objects in the next exact
        // retirement slice or raw checkpoint. Do not start a serial deletion
        // that cannot reserve its cleanup before it changes the member.
        let checkpoint_retirement = rotate && checkpoint_retirement_enabled(self.store.pool());
        let mut batched = BTreeSet::new();
        if rotate && canonical_reclaim_evidence_enabled(self.store.pool()) {
            let candidates: Vec<_> = batch
                .iter()
                .map(|(key, _)| ObjectKey::from_bytes(key.0))
                .filter(|key| !protected_keys.contains(key))
                .collect();
            for keys in candidates.chunks(64) {
                // The Pool reads and verifies the exact placement once. A
                // redirect still needs the ordered filesystem handoff below.
                match self
                    .store
                    .pool_mut()
                    .try_delete_unreachable_raw_batch(keys, |bytes| !encoding::is_dedup_redirect(bytes))
                {
                    Ok(completed) => batched.extend(completed),
                    Err(error) if self.store.pool().requires_receipt_authority_recovery() => {
                        self.arm_mutation_reopen_fence();
                        return Err(error.into());
                    }
                    Err(_) => {}
                }
            }
        }

        enum StrictReclaimPreflight {
            Absent,
            Plain,
            DedupRedirect(ContentFingerprint),
        }

        // Establish every authority needed by an entry before reclaim mutates
        // the object, durable dedup refcount, or session-local dedup index.
        // In particular, never decode redirect or canonical bytes obtained
        // from the raw primary store: a missing, stale, malformed, or changed
        // receipt keeps the exact queue entry pending.
        let keyspace = self.object_keyspace();
        let mut strict_preflight = BTreeMap::new();
        for (object_key, _) in &batch {
            let local_key = tidefs_local_object_store::ObjectKey::from_bytes(object_key.0);
            if batched.contains(&local_key) || protected_keys.contains(&local_key) {
                continue;
            }

            let payload = match self
                .store
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, local_key)
            {
                Ok(Some((payload, _receipt))) => payload,
                Ok(None) => {
                    strict_preflight.insert(local_key, StrictReclaimPreflight::Absent);
                    continue;
                }
                Err(_) => continue,
            };

            if !crate::encoding::is_dedup_redirect(&payload) {
                if checkpoint_retirement {
                    continue;
                }
                strict_preflight.insert(local_key, StrictReclaimPreflight::Plain);
                continue;
            }

            let Ok(canonical_key) = crate::encoding::decode_dedup_redirect(&payload) else {
                continue;
            };
            let canonical_payload = match self
                .store
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, keyspace.scope(canonical_key))
            {
                Ok(Some((payload, _receipt))) => payload,
                Ok(None) | Err(_) => continue,
            };
            let Ok(chunk) = crate::encoding::decode_content_chunk(&canonical_payload) else {
                continue;
            };
            let fingerprint = crate::encoding::compute_content_fingerprint(&chunk.bytes);
            if crate::object_keys::content_dedup_object_key(&fingerprint) != canonical_key {
                continue;
            }
            strict_preflight.insert(
                local_key,
                StrictReclaimPreflight::DedupRedirect(fingerprint),
            );
        }

        if !batch.is_empty() {
            let mut completed_keys: BTreeSet<_> = batched.iter()
                .map(|key| ReclaimObjectKey(*key.as_bytes()))
                .collect();
            // Pool already sealed and verified all three retirement records
            // for these exact rows. Only the serial handoff below can need
            // the extra barrier before forgetting a queue obligation.
            let mut performed_logical_handoff = false;

            for (object_key, _) in &batch {
                let local_key = tidefs_local_object_store::ObjectKey::from_bytes(object_key.0);
                let Some(preflight) = strict_preflight.get(&local_key) else {
                    continue;
                };
                if matches!(preflight, StrictReclaimPreflight::Absent) {
                    completed_keys.insert(*object_key);
                    continue;
                }

                if !matches!(self.store.pool_mut().delete_unreachable_data(local_key), Ok(true)) {
                    continue;
                }
                completed_keys.insert(*object_key);
                performed_logical_handoff = true;

                // Delete the redirect before decrementing its canonical
                // refcount. If deletion fails, retrying the queue entry must
                // not decrement the same live reference again. A crash or
                // refcount-write failure after deletion can retain the
                // canonical longer than necessary, but cannot free data that
                // another redirect still references; mount-time refcount
                // reconstruction repairs that fail-safe overcount.
                let mut canonical_reclaim_key = None;
                if let StrictReclaimPreflight::DedupRedirect(fingerprint) = preflight {
                    let store = self.store.pool_mut().raw_primary_store_mut();
                    let Ok(reclaim_canonical) =
                        crate::dedup_refcount::DedupRefCount::decrement_in_keyspace(
                            store,
                            fingerprint,
                            keyspace,
                        )
                    else {
                        continue;
                    };
                    if reclaim_canonical {
                        canonical_reclaim_key = Some(keyspace.content_dedup(fingerprint));
                    }
                }

                if let Some(canonical_key) = canonical_reclaim_key {
                    let rq_entry = ReclaimQueueEntry::new(
                        ReclaimObjectKey(*canonical_key.as_bytes()),
                        -1,
                        QueueFamily::Extent,
                    );
                    self.filesystem
                        .reclaim_queue
                        .lock()
                        .unwrap()
                        .insert(rq_entry);
                    if let StrictReclaimPreflight::DedupRedirect(fingerprint) = preflight {
                        self.filesystem.dedup_index.borrow_mut().remove(fingerprint);
                    }
                }
            }

            entries_drained = completed_keys.len();

            // Preserve the handoff state while every completed original entry
            // is still present. This sync orders Pool deletion, dedup refcount
            // updates, and any newly queued canonical key before the originals
            // can disappear from the durable queue. Retrying an absent
            // original is idempotent and cannot decrement a live refcount
            // twice.
            if performed_logical_handoff {
                self.persist_local_reclaim_queue(true)?;
            }

            // dequeue_batch is a read-only peek. Protected and uncertain
            // entries already retain their exact obligations; don't rewrite
            // them. Remove only the originals whose handoff completed.
            if !completed_keys.is_empty() && !self.forget_completed_reclaim_entries(&completed_keys, rotate)? {
                // The old exact entries are still selected and replayable.
                // No queue progress is reported for a refused forget.
                entries_drained = 0;
            }
            self.filesystem.total_reclaim_drains += 1;
            self.filesystem.total_reclaim_entries_drained += entries_drained as u64;
        }

        Ok(ReclaimDrainStats { entries_drained })
    }

    fn forget_completed_reclaim_entries(
        &mut self,
        completed: &BTreeSet<ReclaimObjectKey>,
        mounted: bool,
    ) -> Result<bool> {
        let invalid_queue = |_| FileSystemError::CorruptState {
            reason: "mounted filesystem reclaim queue failed to rebuild after handoff",
        };
        let keyspace = self.object_keyspace();
        let queue = Arc::clone(&self.filesystem.reclaim_queue);
        let mut current = queue.lock().unwrap();
        if mounted && self.store.pool().has_single_raw_checkpoint_inventory()
            && current.encoded_len() <= reclaim_persistence::INLINE_BYTES
            && self.store.filesystem_reclaim_index(keyspace.dataset_id())?.is_none()
        {
            // Durable body/receipt handoff already completed. Do not lose the
            // replay log in memory if a removal-only rewrite cannot begin.
            let mut next = current.clone();
            next.delete_batch(completed).map_err(invalid_queue)?;
            if let Some((key, bytes)) = pending_legacy_filesystem_reclaim_queue(self.store.pool(), keyspace, &next)? {
                let mut preflight_refused = false;
                match self.store.pool_mut().put_inline_reclaim_with_preflight(key, &bytes, &mut preflight_refused) {
                    Ok(()) => {},
                    Err(tidefs_local_object_store::StoreError::NoSpace) if preflight_refused => return Ok(false),
                    Err(error) => return Err(error.into()),
                }
            }
            self.store.pool_mut().sync_all()?;
            *current = next;
            return Ok(true);
        }
        current.delete_batch(completed).map_err(invalid_queue)?;
        drop(current);
        self.persist_local_reclaim_queue(true)?;
        Ok(true)
    }

    /// Build a deferred extent trim plan for a content rewrite.
    ///
    /// For chunked layouts, compares old and new manifests to identify
    /// replaced chunks and returns (old_key, new_key) pairs that defer
    /// reclaim until the replacement receipt is durable.  Retained chunks
    /// are excluded; chunks past the new file size are returned directly for
    /// reclaim (no replacement to gate on).
    ///
    /// For inline layouts, returns (old_key, new_key) for the single
    /// content object.
    fn rewrite_trim_plan_for_layout(
        &self,
        inode_id: InodeId,
        old_layout: &ContentLayout,
        new_record: &InodeRecord,
    ) -> Result<RewriteTrimPlan> {
        let keyspace = self.object_keyspace();
        let mut plan = RewriteTrimPlan::default();
        match old_layout {
            ContentLayout::Chunked(ref old_manifest) => {
                let content_reader = self.mounted_content_reader();
                let new_layout = content_reader.read_layout(inode_id, new_record)?;
                if let ContentLayout::Chunked(ref new_manifest) = new_layout {
                    let (trimmable, deferred) =
                        crate::allocation::obsolete_extent_keys_for_full_replace_in_keyspace(
                            self.store.pool(),
                            inode_id,
                            old_manifest,
                            &new_manifest.chunks,
                            new_manifest.data_version,
                            keyspace,
                        );
                    plan.trimmable = trimmable
                        .into_iter()
                        .map(|key| keyspace.scope(key))
                        .collect();
                    plan.deferred = deferred;
                }
            }
            ContentLayout::Inline(ref old_inline) => {
                let (trimmable, deferred) =
                    crate::allocation::obsolete_extent_keys_for_inline_replace_in_keyspace(
                        self.store.pool(),
                        inode_id,
                        old_inline.data_version,
                        new_record.data_version,
                        keyspace,
                    );
                plan.trimmable = trimmable
                    .into_iter()
                    .map(|key| keyspace.scope(key))
                    .collect();
                plan.deferred = deferred;
            }
        }
        Ok(plan)
    }

    /// Carry the authority returned by the immediately preceding content
    /// writes into reclaim and allocation state. A fully receipted emitted
    /// layout needs no recursive Pool reread; compatibility writers without
    /// that authority retain the strict/deferred path above.
    fn rewrite_side_state_after_content_write(
        &self,
        inode_id: InodeId,
        old_layout: &ContentLayout,
        new_record: &InodeRecord,
        content_write: &ContentWriteOutcome,
    ) -> Result<(RewriteTrimPlan, Option<BTreeMap<ObjectKey, u64>>)> {
        let Some(new_layout) = content_write.receipted_layout() else {
            return Ok((
                self.rewrite_trim_plan_for_layout(inode_id, old_layout, new_record)?,
                None,
            ));
        };
        validate_content_layout(inode_id, new_record, new_layout)?;
        let keyspace = self.object_keyspace();
        let plan = RewriteTrimPlan {
            trimmable: obsolete_extent_keys_after_receipted_full_replace(
                inode_id, old_layout, new_layout,
            )
            .into_iter()
            .map(|key| keyspace.scope(key))
            .collect(),
            ..RewriteTrimPlan::default()
        };
        let allocation_entries = content_allocation_entries_for_layout(inode_id, new_layout)?
            .into_iter()
            .map(|(key, grains)| (keyspace.scope(key), grains))
            .collect();
        Ok((plan, Some(allocation_entries)))
    }

    fn apply_rewrite_trim_plan(&mut self, plan: RewriteTrimPlan) {
        crate::allocation::queue_extent_keys_for_reclaim(
            &self.filesystem.reclaim_queue,
            &plan.trimmable,
        );
        self.filesystem.deferred_rewrite_trims.extend(plan.deferred);
    }

    fn account_rewrite_replaced_data(&mut self, replaced_data_bytes: u64) {
        if replaced_data_bytes == 0 {
            return;
        }
        self.filesystem
            .state
            .space_accounting
            .track_physical_free(replaced_data_bytes);
        self.filesystem
            .dataset_capacity
            .record_free(replaced_data_bytes);
    }

    /// Process deferred rewrite extent trims, promoting old extent keys
    ///
    /// For each `(old_key, new_key)` pair recorded during a rewrite,
    /// checks whether the replacement receipt for `new_key` is durable
    /// in the pool.  When durable, queues `old_key` for immediate reclaim
    /// and removes the pair from the deferred list.  Pairs whose
    /// replacement is not yet durable stay in the list for a future cycle.
    ///
    /// Called after each commit_group commit to bound deferred-trim
    /// accumulation and prevent unbounded capacity drift.
    pub fn process_deferred_rewrite_trims(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("process deferred rewrite trims")?;
        if self.filesystem.deferred_rewrite_trims.is_empty() {
            return Ok(());
        }

        let mut promoted = Vec::new();
        let mut remaining = Vec::new();
        let keyspace = self.object_keyspace();

        for (old_key, new_key) in self.filesystem.deferred_rewrite_trims.drain(..) {
            if crate::allocation::replacement_key_receipt_is_durable_in_keyspace(
                self.store.pool(),
                new_key,
                keyspace,
            ) {
                promoted.push(keyspace.scope(old_key));
            } else {
                remaining.push((old_key, new_key));
            }
        }

        if !promoted.is_empty() {
            crate::allocation::queue_extent_keys_for_reclaim(
                &self.filesystem.reclaim_queue,
                &promoted,
            );
        }

        self.filesystem.deferred_rewrite_trims = remaining;
        Ok(())
    }
    /// Mutate the page-cache dirty tracker without exposing a guard that can
    /// escape the mounted mutation fence.
    pub fn with_dirty_page_tracker_mut<T>(
        &self,
        mutate: impl FnOnce(&mut DirtyPageTracker) -> T,
    ) -> Result<T> {
        self.ensure_mutation_allowed("mutate mounted dirty-page tracker")?;
        let mut tracker = self.filesystem.dirty_page_tracker.borrow_mut();
        Ok(mutate(&mut tracker))
    }

    /// Mutate the page cache and dirty tracker under one bounded fence check.
    pub fn with_page_cache_and_dirty_page_tracker_mut<T>(
        &self,
        mutate: impl FnOnce(&mut PageCache, &mut DirtyPageTracker) -> T,
    ) -> Result<T> {
        self.ensure_mutation_allowed("mutate mounted page-cache state")?;
        let mut cache = self.filesystem.page_cache.borrow_mut();
        let mut tracker = self.filesystem.dirty_page_tracker.borrow_mut();
        Ok(mutate(&mut cache, &mut tracker))
    }

    /// Return current page cache stats: (resident_bytes, page_count).
    pub fn page_cache_stats(&self) -> (u64, usize) {
        let cache = self.filesystem.page_cache.borrow();
        (cache.resident_bytes(), cache.page_count())
    }

    /// Trigger LRU eviction if the page cache is above the high watermark.
    /// Evicts clean pages until the cache is at or below the low watermark.
    pub fn page_cache_maybe_reclaim(&self) -> Result<usize> {
        self.ensure_mutation_allowed("reclaim mounted page cache")?;
        Ok(self.page_cache_maybe_reclaim_unchecked())
    }

    fn page_cache_maybe_reclaim_unchecked(&self) -> usize {
        let (evicted, stats) = {
            let mut cache = self.filesystem.page_cache.borrow_mut();
            let dt = self.filesystem.dirty_page_tracker.borrow();

            use page_cache::reclaim::{PageCacheReclaimer, ReclaimWatermarks};
            let wm = ReclaimWatermarks::default();
            let mut reclaimer = PageCacheReclaimer::new(&mut cache, &dt, wm);

            if reclaimer.above_high_watermark() {
                let n = reclaimer.evict_to_low_watermark();
                (n, reclaimer.stats)
            } else {
                (0, reclaimer.stats)
            }
        };
        if evicted > 0 {
            self.filesystem.page_reclaim_stats.borrow_mut().merge(stats);
        }
        evicted
    }

    /// Insert a page into the cache and trigger reclaim if the cache
    /// exceeds the high watermark. Returns the evicted page if one with
    /// the same key was already present.
    pub fn insert_page_and_maybe_reclaim(
        &self,
        key: PageKey,
        page: CachedPage,
    ) -> Result<Option<CachedPage>> {
        self.ensure_mutation_allowed("insert mounted page-cache entry")?;
        let mut cache = self.filesystem.page_cache.borrow_mut();
        let old = cache.insert(key, page);
        drop(cache);
        self.page_cache_maybe_reclaim_unchecked();
        Ok(old)
    }

    /// Evict all clean pages for an inode from the page cache.
    /// Called when an inode is evicted or unlinked.
    pub fn page_cache_evict_inode(&self, inode_id: InodeId) -> Result<usize> {
        self.ensure_mutation_allowed("evict mounted inode page cache")?;
        Ok(self.page_cache_evict_inode_unchecked(inode_id))
    }

    fn page_cache_evict_inode_unchecked(&self, inode_id: InodeId) -> usize {
        let (evicted, stats) = {
            let mut cache = self.filesystem.page_cache.borrow_mut();
            let dt = self.filesystem.dirty_page_tracker.borrow();

            use page_cache::reclaim::{PageCacheReclaimer, ReclaimWatermarks};
            let wm = ReclaimWatermarks::default();
            let mut reclaimer = PageCacheReclaimer::new(&mut cache, &dt, wm);

            let n = reclaimer.evict_inode(inode_id);
            (n, reclaimer.stats)
        };
        if evicted > 0 {
            self.filesystem.page_reclaim_stats.borrow_mut().merge(stats);
        }
        evicted
    }

    /// Return cumulative page cache reclaim statistics.
    /// Accumulates across all eviction calls since filesystem open.
    pub fn page_cache_reclaim_stats(&self) -> page_cache::reclaim::ReclaimStats {
        *self.filesystem.page_reclaim_stats.borrow()
    }
    pub fn reclaim_unprotected_objects(
        &mut self,
        policy: RootRetentionPolicy,
    ) -> Result<SafeReclamationReport> {
        self.ensure_mutation_allowed("reclaim unprotected objects")?;
        let plan = self.root_retention_plan(policy)?;
        if plan.has_retention_debt() {
            return Err(FileSystemError::RetentionDebt {
                required: plan.retention_debt.policy_required_committed_roots,
                available: plan.retention_debt.valid_committed_roots_available,
                missing: plan.retention_debt.missing_committed_roots,
            });
        }
        let expected_roots = plan.protected_committed_roots.clone();
        let expected_root_slot_locations = plan.protected_root_slot_locations.len();
        let selected_root_before = plan.audit.selected_root.clone();
        let mut protected_object_keys = plan.protected_object_keys.clone();
        protected_object_keys.extend(self.store.canonical_root_object_keys()?);
        let (root_state, root_record) = load_canonical_committed_state_for_dataset(
            &self.store,
            tidefs_pool_runtime::ROOT_DATASET_ID,
            self.filesystem.root_authentication_key,
        )?;
        let mut canonical_roots = snapshot_retained_roots(&root_state);
        let canonical_root = root_record.summary();
        if !canonical_roots.contains(&canonical_root) {
            canonical_roots.push(canonical_root);
        }
        let store_report = self
            .store
            .pool_mut()
            .compact_retaining(&protected_object_keys, &plan.protected_root_slot_locations)?;
        let root_authentication_key = self.filesystem.root_authentication_key;
        let audit = audit_recovery_pool(self.store.pool_mut(), root_authentication_key)?;
        let _ = canonical_filesystem_dataset_object_keys(&mut self.store, root_authentication_key)?;
        let recovery_policy = self.filesystem.recovery_policy;
        let mut authority = MountedOpenRecoveryAuthority::raw_only_for_dataset(
            self.store.pool_mut(),
            tidefs_pool_runtime::ROOT_DATASET_ID,
            root_authentication_key,
            recovery_policy,
        );
        for expected in &expected_roots {
            let expected_root = root_commit_from_summary(expected);
            let _ = authority.load_committed_root_state(&expected_root)?;
            if canonical_roots.contains(expected) {
                continue;
            }
            if authority
                .root_slot_locations_for_summary(expected)?
                .is_empty()
            {
                return Err(FileSystemError::CorruptState {
                    reason: "safe reclamation lost a protected root-slot location",
                });
            }
        }
        let selected_generation_after = audit.selected_root.as_ref().map(|root| root.generation);
        if audit.selected_root != selected_root_before {
            return Err(FileSystemError::CorruptState {
                reason: "safe reclamation changed the selected committed root",
            });
        }
        Ok(SafeReclamationReport {
            spec: SAFE_LOCAL_RECLAMATION_GC_SPEC,
            retention_plan: plan,
            store: store_report,
            protected_committed_roots_preserved: expected_roots.len(),
            protected_root_slot_locations_preserved: expected_root_slot_locations,
            selected_generation_after,
            mutating_reclamation_allowed: true,
            production_fsck_required: false,
        })
    }

    pub fn safe_reclaim_unprotected_objects(&mut self) -> Result<SafeReclamationReport> {
        self.ensure_mutation_allowed("safely reclaim unprotected objects")?;
        self.reclaim_unprotected_objects(RootRetentionPolicy::safe_default())
    }

    /// Explicitly compact the object store when the waste ratio exceeds
    /// the configured threshold. No-op when below threshold.
    ///
    /// This intentionally is not called from the foreground commit path:
    /// root-retention planning scans the object index and can pin a FUSE
    /// request thread behind unrelated writes. Mounted foreground I/O advances
    /// incremental cleanup through `tick_background_services`; full safe
    /// reclamation remains an explicit maintenance operation.
    pub fn compact_if_waste_exceeds_threshold(&mut self) -> Result<Option<SafeReclamationReport>> {
        self.ensure_mutation_allowed("compact mounted object store")?;
        if self
            .store
            .pool()
            .should_compact(self.filesystem.auto_compaction_waste_threshold)
        {
            return self.safe_reclaim_unprotected_objects().map(Some);
        }
        Ok(None)
    }

    /// Set the explicit compaction waste threshold.
    ///
    /// When the ratio of tombstone records to total (tombstone + live) exceeds
    /// this value, [`compact_if_waste_exceeds_threshold`](Self::compact_if_waste_exceeds_threshold)
    /// will perform safe reclamation. The default is 0.25 (25%).
    #[cfg(test)]
    pub(crate) fn set_auto_compaction_waste_threshold(&mut self, threshold: f64) -> Result<()> {
        self.ensure_mutation_allowed("set mounted compaction threshold")?;
        self.filesystem.auto_compaction_waste_threshold = threshold;
        Ok(())
    }

    pub fn mount_invariant_report(&self) -> Result<MountInvariantReport> {
        mount_invariant_report_from_state(&self.filesystem.state)
    }

    pub fn live_invariant_report(&self) -> Result<MountInvariantReport> {
        self.mount_invariant_report()
    }

    /// Run a full scrub-repair-re-scrub cycle on all inodes.
    ///
    /// Returns the repair log with actual outcomes applied.
    /// On mount, this classifies any corruption detected by a previous
    /// background scrub and dispatches only receipt-backed repair work before
    /// user I/O begins.
    #[cfg(feature = "distributed-repair")]
    pub fn repair_cycle(&mut self) -> Result<RepairLog> {
        self.ensure_mutation_allowed("run repair cycle")?;
        use crate::crash_hooks::check_crash_hook;
        use tidefs_local_object_store::CrashInjectionPoint;
        if !self.filesystem.recovery_policy.allows_repair_writeback() {
            return Ok(RepairLog::new());
        }

        // Populate the scheduling bridge from scrub findings.
        let _ledger = self.schedule_scrub_repairs()?;

        check_crash_hook(CrashInjectionPoint::RepairBeforeApply);

        // Dispatch prioritized repairs from the bridge.
        self.dispatch_scheduled_repairs()
    }

    /// Run a scrub pass and populate the repair scheduling bridge.
    ///
    /// Scrubs all inode content, records corruption validation into a BLAKE3-verified
    /// [`ScrubRepairLedger`], and classifies findings through receipt-gated
    /// repair and rebake admission via [`run_scrub_repair_scheduling`].
    ///
    /// Current runtime scrub rows do not carry placement receipts, so scheduling
    /// records blocked evidence counters instead of claiming a dispatchable
    /// repair source set.
    ///
    /// Returns the validation ledger. The scheduling bridge is stored on `self`
    /// and consumed by [`dispatch_scheduled_repairs`](Self::dispatch_scheduled_repairs).
    #[cfg(feature = "distributed-repair")]
    pub fn schedule_scrub_repairs(
        &mut self,
    ) -> Result<tidefs_scrub::scrub_repair::ScrubRepairLedger> {
        self.ensure_mutation_allowed("schedule scrub repairs")?;
        if !self.filesystem.recovery_policy.allows_repair_writeback() {
            return Ok(tidefs_scrub::scrub_repair::ScrubRepairLedger::new());
        }
        let keyspace = self.object_keyspace();
        let pool = self.store.pool();
        let report = crate::scrub::scrub_inodes_content_with_pool_in_keyspace(
            pool.raw_primary_store(),
            &self.filesystem.state.inodes,
            Some(pool),
            keyspace,
        )?;

        // Populate the scheduling bridge with receipt-gated admission state.
        let schedule = crate::scrub_repair_integration::run_scrub_repair_scheduling(&report);
        self.filesystem.scrub_repair_schedule = Some(schedule);

        // Also record validation in the BLAKE3-verified ledger.
        Ok(crate::scrub_repair_integration::run_scrub_repair_pass(
            &report,
        ))
    }

    /// Legacy read-only scrub repair pass — records validation only.
    ///
    /// Prefer [`schedule_scrub_repairs`](Self::schedule_scrub_repairs) for
    /// the full detect→schedule→dispatch pipeline. This method remains for
    /// callers that only need the validation ledger.
    #[cfg(feature = "distributed-repair")]
    pub fn scrub_repair_pass(&self) -> Result<tidefs_scrub::scrub_repair::ScrubRepairLedger> {
        if !self.filesystem.recovery_policy.allows_repair_writeback() {
            return Ok(tidefs_scrub::scrub_repair::ScrubRepairLedger::new());
        }
        let keyspace = self.object_keyspace();
        let pool = self.store.pool();
        let report = crate::scrub::scrub_inodes_content_with_pool_in_keyspace(
            pool.raw_primary_store(),
            &self.filesystem.state.inodes,
            Some(pool),
            keyspace,
        )?;
        Ok(crate::scrub_repair_integration::run_scrub_repair_pass(
            &report,
        ))
    }

    /// Dispatch prioritized repair jobs from the scheduling bridge through
    /// the repair pipeline.
    ///
    /// Consumes the schedule populated by [`schedule_scrub_repairs`], dispatches
    /// each repair job in priority order (Immediate → Urgent → Normal → Background)
    /// through the existing repair resolution and application pipeline, and
    /// records outcomes.
    ///
    /// Repaired jobs are marked resolved in the bridge; failed jobs are
    /// escalated for retry or marked exhausted.
    ///
    /// Returns the repair log with applied outcomes, or an empty log if
    /// no schedule is pending.
    #[cfg(feature = "distributed-repair")]
    pub fn dispatch_scheduled_repairs(&mut self) -> Result<RepairLog> {
        self.ensure_mutation_allowed("dispatch scheduled repairs")?;
        use crate::crash_hooks::check_crash_hook;
        use tidefs_local_object_store::CrashInjectionPoint;
        let mut schedule = match self.filesystem.scrub_repair_schedule.take() {
            Some(s) => s,
            None => return Ok(RepairLog::new()),
        };

        let repair_blocked_missing = schedule.bridge.stats().entries_blocked_missing_receipt;
        let repair_blocked_stale = schedule.bridge.stats().entries_blocked_stale_receipt;
        let rebake_blocked_missing = schedule.rebake.entries_blocked_missing_receipt();
        let rebake_blocked_stale = schedule.rebake.entries_blocked_stale_receipt();
        let has_blocked_evidence = repair_blocked_missing != 0
            || repair_blocked_stale != 0
            || rebake_blocked_missing != 0
            || rebake_blocked_stale != 0;

        if !schedule.bridge.has_work() && !has_blocked_evidence {
            return Ok(RepairLog::new());
        }

        eprintln!(
            "repair-dispatch: {} pending repair jobs, {} rebake entries, repair evidence blocked missing={} stale={}, rebake evidence blocked missing={} stale={}",
            schedule.bridge.pending_count(),
            schedule.rebake.entries_generated(),
            repair_blocked_missing,
            repair_blocked_stale,
            rebake_blocked_missing,
            rebake_blocked_stale,
        );

        if !schedule.bridge.has_work() {
            return Ok(RepairLog::new());
        }

        check_crash_hook(CrashInjectionPoint::RepairBeforeWriteback);

        let mut content_layout_cache: BTreeMap<InodeId, ContentLayout> = BTreeMap::new();
        let keyspace = self.object_keyspace();
        let applied = crate::scrub_repair_integration::dispatch_repair_from_bridge_in_keyspace(
            &mut schedule.bridge,
            &mut self.filesystem.state,
            self.store.pool_mut().raw_primary_store_mut(),
            &mut content_layout_cache,
            keyspace,
        );
        check_crash_hook(CrashInjectionPoint::RepairAfterWriteback);

        // Re-scrub repaired inodes to verify healing.
        let mut re_scrub_inodes: BTreeMap<InodeId, InodeRecord> = BTreeMap::new();
        for entry in &applied.entries {
            if entry.outcome != RepairOutcome::Skipped {
                let inode_id = InodeId::new(entry.block_id.inode_id);
                if let Some(record) = self.filesystem.state.inodes.get(&inode_id) {
                    re_scrub_inodes.insert(inode_id, record.clone());
                }
            }
        }

        if !re_scrub_inodes.is_empty() {
            let pool = self.store.pool();
            match crate::scrub::scrub_inodes_content_with_pool_in_keyspace(
                pool.raw_primary_store(),
                &re_scrub_inodes,
                Some(pool),
                keyspace,
            ) {
                Ok(re_report) => {
                    if !re_report.is_clean() {
                        eprintln!(
                            "repair-dispatch: {} blocks still corrupt after scheduled repair, marking inodes",
                            re_report.blocks_corrupt,
                        );
                        for violation in &re_report.violations {
                            let inode_id = InodeId::new(violation.block_id.inode_id);
                            self.filesystem.state.corrupted_inodes.insert(inode_id);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("repair-dispatch: re-scrub error: {e}");
                }
            }
        }

        Ok(applied)
    }

    /// Drive one cycle of the background service scheduler.
    ///
    /// Dispatches ticks to all registered services that have work,
    /// in priority order with round-robin fairness. Call periodically
    /// (e.g. after commits, on a timer, or from the embedding application)
    /// to keep background work progressing.
    pub fn tick_background_services(&mut self) -> Result<()> {
        self.tick_background_services_with_reclaim(LOCAL_RECLAIM_BATCH)
    }

    fn tick_background_services_with_reclaim(&mut self, reclaim_limit: usize) -> Result<()> {
        self.ensure_mutation_allowed("run background mutation services")?;
        // Process deferred rewrite extent trims: promote old extent keys to
        // the reclaim queue once their replacement receipt is durable.
        // INTENT: rewrite-path extent trimming with receipt durability gating (issue #377)
        let deferred_before = self.filesystem.deferred_rewrite_trims.len();
        self.process_deferred_rewrite_trims()?;
        if reclaim_limit == 0 && self.filesystem.deferred_rewrite_trims.len() < deferred_before {
            // Promotion happens after publication. Do not lose the promoted
            // obligations if the owner dies before the idle consumer runs.
            self.persist_local_reclaim_queue(true)?;
        }

        // --- Duty 2: drain reclaim queue into object-store authority ---
        // Hands off local B+tree reclaim queue entries through Pool::delete().
        // The lower receipt-bound queue remains pending: mounted physical
        // freeing needs exact obsolete-placement tokens bound to an
        // authenticated filesystem root, which the current queue does not
        // persist.
        if reclaim_limit != 0 {
            self.drain_local_reclaim_queue_with_limit(reclaim_limit, self.idle_reclaim, None)?;
        }

        // --- Duty 3: dispatch pending scrub-triggered repairs ---
        // The background scrubber sets scrub_corruption_detected when it finds
        // on-disk corruption.  Duty 3 picks up that signal, re-scrubs through
        // the live store, schedules prioritized repairs, and dispatches them
        // without blocking foreground I/O beyond a single tick.
        #[cfg(feature = "distributed-repair")]
        if let Some(ref flag) = self.filesystem.scrub_corruption_detected {
            if flag.swap(false, Ordering::SeqCst) {
                if self.filesystem.recovery_policy.allows_repair_writeback() {
                    if let Err(e) = self.repair_cycle() {
                        eprintln!("background-services: repair cycle from scrub flag failed: {e}");
                    }
                }
            }
        }
        Ok(())
    }

    /// Prepare exact content and inode reclaim entries for every orphan whose
    /// inode record is still present. All strict Pool reads complete before
    /// the in-memory queue changes, so an uncertain manifest leaves namespace
    /// and orphan state untouched and the mount fails closed.
    fn prepare_orphan_reclaim_entries(&mut self) -> Result<usize> {
        let orphan_ids = self
            .filesystem
            .orphan_index
            .lock()
            .unwrap()
            .collect_inode_ids();
        let mut prepared = BTreeMap::new();
        let mut retained_records = Vec::new();

        for inode_id_raw in orphan_ids {
            let inode_id = InodeId::new(inode_id_raw);
            let Some(record) = self.filesystem.state.inodes.get(&inode_id).cloned() else {
                // A committed unlink removes the inode from the current root;
                // its already-persisted exact queue remains the authority.
                continue;
            };
            if record.nlink > 0 {
                continue;
            }

            if record.nlink == 0 {
                retained_records.push(record.clone());
            }

            if record.is_file_like() {
                for entry in inode_content_reclaim_entries(
                    self.store.pool(),
                    &record,
                    true,
                    self.object_keyspace(),
                )? {
                    prepared.insert(entry.object_key, entry);
                }
            }
            let inode_key = self.object_keyspace().inode(inode_id);
            let tombstone = ReclaimQueueEntry::new(
                ReclaimObjectKey(*inode_key.as_bytes()),
                -1,
                ReclaimQueueFamily::InodeTombstone,
            );
            prepared.insert(tombstone.object_key, tombstone);
        }

        let mut queue = self.filesystem.reclaim_queue.lock().unwrap();
        let mut inserted = 0;
        for entry in prepared.into_values() {
            inserted += usize::from(queue.insert(entry));
        }
        drop(queue);
        for record in &retained_records {
            self.account_final_orphan_release(record);
        }
        Ok(inserted)
    }

    /// Mount-time orphan cleanup: synchronously reclaim all orphaned
    /// inodes from the persistent orphan index.
    ///
    /// Called from `open` after intent log replay. Exact content and inode
    /// keys enter the durable mounted reclaim queue first; metadata cleanup
    /// then removes extent maps, stale directory entries, inode records, and
    /// orphan markers without raw-store content access.
    ///
    /// Returns statistics about the cleanup pass.
    pub(crate) fn cleanup_orphans(&mut self) -> Result<OrphanCleanupStats> {
        self.ensure_mutation_allowed("clean up mounted orphan inodes")?;
        let reclaim_entries_queued = self.prepare_orphan_reclaim_entries()?;
        let mut stats = orphan_cleanup::cleanup_orphans(
            &mut self.filesystem.state,
            &self.filesystem.orphan_index,
        )?;
        stats.reclaim_entries_queued = reclaim_entries_queued;
        if stats.inodes_removed_from_state > 0
            || stats.directory_entries_removed > 0
            || stats.extent_maps_freed > 0
        {
            self.filesystem.state.generation =
                self.filesystem.state.generation.checked_add(1).ok_or(
                    FileSystemError::CorruptState {
                        reason: "orphan cleanup exhausted filesystem generation space",
                    },
                )?;
        }
        Ok(stats)
    }

    pub fn stats(&self) -> FileSystemStats {
        let namespace = self.namespace_stats();
        FileSystemStats {
            inode_count: namespace.inode_count,
            directory_count: namespace.directory_count,
            file_count: namespace.file_count,
            symlink_count: namespace.symlink_count,
            snapshot_count: namespace.snapshot_count,
            next_inode_id: namespace.next_inode_id,
            filesystem_generation: namespace.generation,
            object_store: self.store.pool().store_stats(),
        }
    }

    fn namespace_stats(&self) -> FileSystemNamespaceStats {
        let mut directory_count = 0_usize;
        let mut file_count = 0_usize;
        let mut symlink_count = 0_usize;
        for inode in self.filesystem.state.inodes.values() {
            match inode.kind() {
                NodeKind::Dir => directory_count += 1,
                NodeKind::File => file_count += 1,
                NodeKind::Symlink => symlink_count += 1,
                _ => {}
            }
        }
        FileSystemNamespaceStats {
            inode_count: self.filesystem.state.inodes.len(),
            directory_count,
            file_count,
            symlink_count,
            snapshot_count: self.filesystem.state.snapshots.len(),
            next_inode_id: self.filesystem.state.next_inode_id_raw(),
            generation: self.filesystem.state.generation,
        }
    }

    fn attached_namespace_stats(&mut self, dataset: DatasetId) -> Option<FileSystemNamespaceStats> {
        if !self.filesystem_is_attached(dataset) {
            return None;
        }
        let previous = self.mounted_dataset_id();
        self.select_attached_filesystem(*dataset.as_bytes());
        let stats = self.namespace_stats();
        self.select_attached_filesystem(previous);
        Some(stats)
    }

    /// Attach cache-governor accounting to the inode cache.
    ///
    /// Inode-record and directory-associated state charges
    /// [`tidefs_cache_core::BudgetCategory::InodeState`] in the current
    /// mounted dataset's governor budget partition.
    #[cfg(test)]
    pub(crate) fn set_cache_governor(&self, governor: tidefs_cache_core::Governor) -> Result<()> {
        self.ensure_mutation_allowed("set mounted cache governor")?;
        let partition = self.cache_budget_partition();
        self.filesystem
            .inode_cache
            .borrow_mut()
            .set_governor(governor, partition);
        Ok(())
    }

    pub const fn allocator_policy(&self) -> LocalStorageAllocatorPolicy {
        self.filesystem.allocator_policy
    }

    #[cfg(test)]
    pub(crate) fn update_allocator_policy(
        &mut self,
        policy: LocalStorageAllocatorPolicy,
    ) -> Result<()> {
        self.ensure_mutation_allowed("update mounted allocator policy")?;
        policy.validate()?;
        self.filesystem.allocator_policy = policy;
        // Update the capacity authority so statfs-derived block
        // counts reflect the new configured capacity ceiling.
        self.filesystem
            .dataset_capacity
            .set_total_bytes(policy.content_capacity_bytes);
        // Recreate optional policy-observation state with the new capacity.
        #[cfg(feature = "policy-observation")]
        {
            self.filesystem.obligation_ledger = Box::new(ObligationLedger::new(
                policy.content_capacity_bytes / content_chunk_size() as u64,
            ));
            self.filesystem.budget_domain = BudgetDomain::new(
                BudgetDomainId::from_str("default"),
                "default".into(),
                policy.content_capacity_bytes,
                ReserveClass::Rebuild,
                policy.content_capacity_bytes / 10,
                policy.content_capacity_bytes / 5,
            );
        }
        Ok(())
    }

    /// Look up extents for `inode_id` in the given logical range.
    ///
    /// Returns clipped [`tidefs_extent_map::ExtentMapEntryV2`] entries
    /// that intersect `[logical_offset, logical_offset + length)`.
    /// Uses the in-memory extent allocator tracking per-inode extents.
    #[must_use]
    pub fn lookup_extents(
        &self,
        inode_id: u64,
        logical_offset: u64,
        length: u64,
    ) -> Vec<tidefs_extent_map::ExtentMapEntryV2> {
        self.filesystem
            .extent_allocator
            .lookup_extents(inode_id, logical_offset, length)
    }

    fn accounted_extent_bytes(&self, inode_id: InodeId, offset: u64, length: u64) -> (u64, u64) {
        let mut data_bytes = 0u64;
        let mut reserved_bytes = 0u64;
        let range_end = offset.saturating_add(length);
        for extent in self
            .extent_allocator
            .lookup_extents(inode_id.0, offset, length)
        {
            let start = extent.logical_offset.max(offset);
            let end = extent.end_offset().min(range_end);
            let len = end.saturating_sub(start);
            if extent.is_unwritten() {
                reserved_bytes = reserved_bytes.saturating_add(len);
            } else if extent.is_data() || extent.is_pending_data() {
                data_bytes = data_bytes.saturating_add(len);
            }
        }
        (data_bytes, reserved_bytes)
    }

    /// Project an inode record through this owner's live extent authority.
    ///
    /// Logical size does not describe allocated space for sparse files. DATA,
    /// PENDING_DATA, and UNWRITTEN extents do, including KEEP_SIZE reservations
    /// beyond EOF.
    pub(crate) fn inode_attr(&self, record: &InodeRecord) -> InodeAttr {
        let mut attr = record.to_inode_attr();
        let (data_bytes, reserved_bytes) =
            self.accounted_extent_bytes(record.inode_id, 0, u64::MAX);
        attr.posix.blocks_512 = data_bytes.saturating_add(reserved_bytes).div_ceil(512);
        attr
    }

    fn data_write_space_delta(
        &self,
        inode_id: InodeId,
        ranges: &[(u64, u64)],
    ) -> Result<SpaceDelta> {
        let mut written_bytes = 0_u64;
        let mut replaced_data_bytes = 0_u64;
        let mut replaced_reserved_bytes = 0_u64;
        for &(offset, length) in ranges {
            written_bytes =
                written_bytes
                    .checked_add(length)
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })?;
            let (extent_data_bytes, reserved_bytes) =
                self.accounted_extent_bytes(inode_id, offset, length);
            replaced_data_bytes = replaced_data_bytes.checked_add(extent_data_bytes).ok_or(
                FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                },
            )?;
            replaced_reserved_bytes = replaced_reserved_bytes.checked_add(reserved_bytes).ok_or(
                FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                },
            )?;
        }

        let logical_used_delta = i64::try_from(
            i128::from(written_bytes).saturating_sub(i128::from(replaced_data_bytes)),
        )
        .map_err(|_| FileSystemError::SizeOverflow {
            requested: written_bytes.max(replaced_data_bytes),
        })?;
        let reserved_delta = i64::try_from(i128::from(replaced_reserved_bytes).saturating_neg())
            .map_err(|_| FileSystemError::SizeOverflow {
                requested: replaced_reserved_bytes,
            })?;
        Ok(SpaceDelta {
            logical_used_delta,
            reserved_delta,
            ..SpaceDelta::ZERO
        })
    }

    fn unaccounted_extent_ranges(
        &self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Vec<(u64, u64)> {
        if length == 0 {
            return Vec::new();
        }
        let range_end = offset.saturating_add(length);
        let mut extents = self
            .extent_allocator
            .lookup_extents(inode_id.0, offset, length);
        extents.sort_by_key(|extent| extent.logical_offset);

        let mut ranges = Vec::new();
        let mut cursor = offset;
        for extent in extents {
            let start = extent.logical_offset.max(offset);
            let end = extent.end_offset().min(range_end);
            if start > cursor {
                ranges.push((cursor, start - cursor));
            }
            if end > cursor {
                cursor = end;
            }
        }
        if cursor < range_end {
            ranges.push((cursor, range_end - cursor));
        }
        ranges
    }

    fn content_range_has_materialized_data(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        length: u64,
    ) -> Result<bool> {
        if length == 0 || offset >= record.size {
            return Ok(false);
        }
        let effective_length = record.size.saturating_sub(offset).min(length);
        let layout = self.read_committed_content_layout(inode_id, record)?;
        match layout {
            ContentLayout::Inline(content) => {
                let start = usize::try_from(offset)
                    .map_err(|_| FileSystemError::SizeOverflow { requested: offset })?;
                let len = usize::try_from(effective_length).map_err(|_| {
                    FileSystemError::SizeOverflow {
                        requested: effective_length,
                    }
                })?;
                let end = start.saturating_add(len).min(content.bytes.len());
                Ok(start < end && content.bytes[start..end].iter().any(|byte| *byte != 0))
            }
            ContentLayout::Chunked(manifest) => {
                let len = usize::try_from(effective_length).map_err(|_| {
                    FileSystemError::SizeOverflow {
                        requested: effective_length,
                    }
                })?;
                let Some((first_chunk, last_chunk)) =
                    overlay_chunk_index_bounds(manifest.chunk_size, record.size, offset, len)?
                else {
                    return Ok(false);
                };
                for chunk_index in first_chunk..=last_chunk {
                    if find_chunk_in_manifest(&manifest, chunk_index)
                        .is_some_and(|chunk_ref| !chunk_ref.is_hole())
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
        }
    }

    fn materialized_content_bytes_in_ranges(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        ranges: &[(u64, u64)],
    ) -> Result<u64> {
        if ranges.is_empty() || record.size == 0 {
            return Ok(0);
        }
        let layout = self.read_committed_content_layout(inode_id, record)?;
        Self::materialized_layout_bytes_in_ranges(&layout, record.size, ranges)
    }

    fn materialized_layout_bytes_in_ranges(
        layout: &ContentLayout,
        size: u64,
        ranges: &[(u64, u64)],
    ) -> Result<u64> {
        if ranges.is_empty() || size == 0 {
            return Ok(0);
        }
        let mut bytes = 0_u64;
        match layout {
            ContentLayout::Inline(content) => {
                let content_len = u64::try_from(content.bytes.len()).map_err(|_| {
                    FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    }
                })?;
                for &(offset, length) in ranges {
                    let end = offset.saturating_add(length).min(content_len);
                    if end > offset {
                        bytes = bytes.checked_add(end - offset).ok_or(
                            FileSystemError::SizeOverflow {
                                requested: u64::MAX,
                            },
                        )?;
                    }
                }
            }
            ContentLayout::Chunked(manifest) => {
                let chunk_size = u64::from(manifest.chunk_size);
                for &(offset, length) in ranges {
                    let len = usize::try_from(length)
                        .map_err(|_| FileSystemError::SizeOverflow { requested: length })?;
                    let Some((first_chunk, last_chunk)) =
                        overlay_chunk_index_bounds(manifest.chunk_size, size, offset, len)?
                    else {
                        continue;
                    };
                    let range_end = offset.saturating_add(length).min(size);
                    for chunk_index in first_chunk..=last_chunk {
                        let Some(chunk_ref) = find_chunk_in_manifest(manifest, chunk_index) else {
                            continue;
                        };
                        if chunk_ref.is_hole() {
                            continue;
                        }
                        let chunk_start = chunk_index.saturating_mul(chunk_size);
                        let chunk_end = chunk_start.saturating_add(u64::from(chunk_ref.len));
                        let start = offset.max(chunk_start);
                        let end = range_end.min(chunk_end);
                        if end > start {
                            bytes = bytes.checked_add(end - start).ok_or(
                                FileSystemError::SizeOverflow {
                                    requested: u64::MAX,
                                },
                            )?;
                        }
                    }
                }
            }
        }
        Ok(bytes)
    }

    fn capacity_replacement_credit_bytes_in_ranges(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        ranges: &[(u64, u64)],
    ) -> Result<u64> {
        let materialized = self.materialized_content_bytes_in_ranges(inode_id, record, ranges)?;
        let reserved = ranges.iter().try_fold(0_u64, |total, &(offset, length)| {
            total
                .checked_add(self.accounted_extent_bytes(inode_id, offset, length).1)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })
        })?;
        materialized
            .checked_add(reserved)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })
    }

    fn reflink_clone_content_plan(
        &self,
        source_inode_id: InodeId,
        source_record: &InodeRecord,
        dest_record: &InodeRecord,
    ) -> Result<(BTreeMap<ObjectKey, u64>, u64, u64)> {
        let content_reader = self.mounted_content_reader();
        let source_layout = content_reader.read_layout(source_inode_id, source_record)?;
        let planned_entries =
            planned_reflink_allocation_entries_for_source_layout(dest_record, &source_layout)?;
        let allocation_bytes = allocation_bytes(&planned_entries)?;
        let materialized_bytes = materialized_content_bytes_for_layout(&source_layout)?;
        Ok((planned_entries, allocation_bytes, materialized_bytes))
    }

    fn record_file_content_extents_from_layout(
        &mut self,
        inode_id: InodeId,
        record: &InodeRecord,
    ) -> Result<()> {
        let content_reader = self.mounted_content_reader();
        let layout = content_reader.read_layout(inode_id, record)?;
        let mut recorded = false;
        match layout {
            ContentLayout::Inline(content) => {
                let len = u64::try_from(content.bytes.len()).map_err(|_| {
                    FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    }
                })?;
                if len > 0 {
                    let _ = self
                        .extent_allocator
                        .allocate_extent(inode_id.0, 0, len, None);
                    recorded = true;
                }
            }
            ContentLayout::Chunked(manifest) => {
                for chunk_ref in manifest.chunks {
                    if chunk_ref.is_hole() {
                        continue;
                    }
                    let offset = content_chunk_start(manifest.chunk_size, chunk_ref.chunk_index)?;
                    let len = u64::from(chunk_ref.len);
                    if len > 0 {
                        let _ = self
                            .extent_allocator
                            .allocate_extent(inode_id.0, offset, len, None);
                        recorded = true;
                    }
                }
            }
        }
        if recorded {
            self.filesystem.state.dirty_extent_maps.insert(inode_id);
        }
        Ok(())
    }

    /// Return a reference to the internal extent allocator (for tests).
    #[must_use]
    pub fn extent_allocator(&self) -> &ExtentAllocator {
        &self.filesystem.extent_allocator
    }

    /// Defragment the extent map for a single inode.
    ///
    /// Merges adjacent extents with the same locator and contiguous logical
    /// ranges. Returns (extents_before, extents_after).
    ///
    /// # Errors
    ///
    /// Returns [`FilesystemError::NotFound`] if the inode has no extent map.
    pub fn defrag_extent_map(
        &mut self,
        ino: InodeId,
    ) -> std::result::Result<(u64, u64), FilesystemError> {
        self.ensure_mutation_allowed("defragment mounted extent map")?;
        let mut extent_maps = self.filesystem.state.extent_maps.lock().unwrap();
        let em = extent_maps.get_mut(&ino).ok_or(FilesystemError::NotFound {
            path: format!("inode:{}", ino.get()),
        })?;
        Ok(em.defrag())
    }
    /// Find the next data offset at or after `offset` for the given inode.
    ///
    /// Per POSIX SEEK_DATA semantics: returns the first byte of the next
    /// allocated extent at or after `offset`. If no data exists at or after
    /// `offset` (i.e., the remainder of the file is a hole, or `offset` is
    /// beyond EOF), returns [`FilesystemError::NotFound`] (mapped to ENXIO).
    ///
    /// Backed by the inode's [`tidefs_extent_map::ExtentMap`] via
    /// [`tidefs_extent_map::ExtentMap::seek_data`].
    ///
    /// # Errors
    ///
    /// Returns [`FilesystemError::NotFound`] when the inode has no extent map
    /// or the extent map reports no data at or after `offset`.
    pub fn seek_data(
        &self,
        ino: InodeId,
        offset: u64,
    ) -> std::result::Result<u64, FilesystemError> {
        let extent_maps = self.filesystem.state.extent_maps.lock().unwrap();
        let em = extent_maps
            .get(&ino)
            .ok_or_else(|| FilesystemError::NotFound {
                path: format!("inode:{}", ino.get()),
            })?;
        em.seek_data(offset).map_err(|_| FilesystemError::NotFound {
            path: format!("inode:{}", ino.get()),
        })
    }

    /// Find the next hole offset at or after `offset` for the given inode.
    ///
    /// Per POSIX SEEK_HOLE semantics: returns the first byte of the next
    /// hole (unallocated region) at or after `offset`. If the file has no
    /// holes (fully allocated), returns the file size. If `offset` is at or
    /// beyond EOF, returns [`FilesystemError::NotFound`] (mapped to ENXIO).
    ///
    /// Backed by the inode's [`tidefs_extent_map::ExtentMap`] via
    /// [`tidefs_extent_map::ExtentMap::seek_hole`].
    ///
    /// # Errors
    ///
    /// Returns [`FilesystemError::NotFound`] when the inode has no extent map
    /// or the extent map reports no hole at or after `offset` (offset >= EOF).
    pub fn seek_hole(
        &self,
        ino: InodeId,
        offset: u64,
    ) -> std::result::Result<u64, FilesystemError> {
        let extent_maps = self.filesystem.state.extent_maps.lock().unwrap();
        let em = extent_maps
            .get(&ino)
            .ok_or_else(|| FilesystemError::NotFound {
                path: format!("inode:{}", ino.get()),
            })?;
        em.seek_hole(offset).map_err(|_| FilesystemError::NotFound {
            path: format!("inode:{}", ino.get()),
        })
    }

    pub fn allocator_report(&mut self) -> Result<LocalStorageAllocatorReport> {
        // Accepted buffered writes publish their pending inode version for
        // immediate stat/read visibility before that version's content object
        // exists in the Pool. Derive the materialized allocation baseline from
        // each buffered inode's last Pool-readable record, then add the dirty
        // bytes below.
        let pool_readable_state = if self.filesystem.buffered_write_base_records.is_empty() {
            None
        } else {
            let mut state = self.filesystem.state.clone();
            let inodes = Arc::make_mut(&mut state.inodes);
            for (inode_id, record) in &self.filesystem.buffered_write_base_records {
                let pool_readable =
                    inodes
                        .get_mut(inode_id)
                        .ok_or(FileSystemError::CorruptState {
                            reason: "buffered write base record has no live inode",
                        })?;
                *pool_readable = record.clone();
            }
            Some(state)
        };
        let mut report = allocator_report_for_state_pool(
            self.store.pool_mut(),
            pool_readable_state
                .as_ref()
                .unwrap_or(&self.filesystem.state),
            self.filesystem.allocator_policy,
            self.filesystem.root_authentication_key,
        )?;
        let dirty_bytes = self.dirty_write_buffer_bytes()?;
        if dirty_bytes > 0 {
            report.current_namespace_allocated_bytes = report
                .current_namespace_allocated_bytes
                .checked_add(dirty_bytes)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            report.allocator_reserved_bytes = report
                .allocator_reserved_bytes
                .checked_add(dirty_bytes)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            report.pending_free_bytes = report
                .allocator_reserved_bytes
                .saturating_sub(report.current_namespace_allocated_bytes);
            report.reusable_free_bytes = report
                .policy
                .content_capacity_bytes
                .saturating_sub(report.allocator_reserved_bytes);
        }
        Ok(report)
    }

    fn dirty_write_buffer_bytes(&self) -> Result<u64> {
        self.filesystem
            .write_buffers
            .values()
            .try_fold(0_u64, |sum, wb| {
                let bytes = u64::try_from(wb.buffered_bytes()).map_err(|_| {
                    FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    }
                })?;
                sum.checked_add(bytes).ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })
            })
    }

    #[cfg(feature = "policy-observation")]
    pub fn claim_ledger_report(&self) -> ClaimLedgerReport {
        use tidefs_types_claim_ledger_core::ClaimReason;
        let summary = self.filesystem.obligation_ledger.reverse_explain_summary();
        let mut claims_by_reason: Vec<(String, u64, usize)> = Vec::new();

        // Aggregate claims by reason
        let mut reason_blocks = [0_u64; 6];
        let mut reason_counts = [0_usize; 6];
        for claim in self.filesystem.obligation_ledger.claims_iter() {
            let idx = claim.reason.as_u32() as usize;
            if idx < 6 {
                reason_blocks[idx] += claim.blocks;
                reason_counts[idx] += 1;
            }
        }
        for v in 0_u32..=5 {
            if reason_counts[v as usize] > 0 {
                let reason = ClaimReason::try_from(v).unwrap_or(ClaimReason::Write);
                claims_by_reason.push((
                    reason.as_str().to_string(),
                    reason_blocks[v as usize],
                    reason_counts[v as usize],
                ));
            }
        }

        ClaimLedgerReport {
            spec: CLAIM_LEDGER_SPEC,
            total_blocks: summary.total_blocks,
            allocated_blocks: summary.allocated_blocks,
            reserved_blocks: summary.reserved_blocks,
            free_blocks: summary.free_blocks,
            claim_count: summary.claim_count,
            reserve_count: summary.reserve_count,
            witness_count: summary.witness_count,
            domain_count: summary.domain_count,
            claims_by_reason,
            reverse_explain_label: format!(
                "{} claims, {} reserved, {} free ({}% util)",
                summary.claim_count,
                summary.reserved_blocks,
                summary.free_blocks,
                if summary.total_blocks > 0 {
                    (summary.allocated_blocks as f64 / summary.total_blocks as f64 * 100.0) as u64
                } else {
                    0
                }
            ),
        }
    }

    /// Capacity for one mounted dataset, with availability constrained by Pool
    /// space and dataset quota rather than attributing all Pool usage to it.
    fn attached_dataset_capacity(&mut self, dataset: DatasetId) -> Result<(u64, u64)> {
        let previous = self.mounted_dataset_id();
        self.select_attached_filesystem(*dataset.as_bytes());
        let result = self.statfs().map(|stats| (
            self.filesystem.dataset_capacity.used_bytes(),
            stats.bavail.saturating_mul(u64::from(stats.frsize)),
        ));
        self.select_attached_filesystem(previous);
        result
    }

    pub fn statfs(&mut self) -> Result<FileSystemStatfs> {
        let physical = self.store.physical_capacity()?;
        let live_pool_counters = PoolPhysicalCountersV1::mounted_authority_from_capacity(
            physical.total_bytes,
            physical.used_bytes,
            StatfsResult::DEFAULT_BLOCK_SIZE,
        );
        let dataset_capacity = self.derive_dataset_capacity_counters();
        // Keep store-layer SpaceBook updated for internal tracking
        // (write/delete auto-updates, persistence). Statfs does not query
        // SpaceBook; it combines dataset accounting with live Pool capacity.
        // A read-only import projects the same counters in memory below but
        // must not request a mutable raw-store handle for this unused cache.
        if !self.store.pool().is_read_only() {
            self.store
                .pool_mut()
                .update_space_book_pool_counters(live_pool_counters);
        }
        // Refresh only the dataset logical/quota projection. The physical
        // limit remains the live Pool view above.
        self.filesystem
            .dataset_capacity
            .refresh_committed_accounting(
                &self.filesystem.state.space_accounting,
                dataset_capacity,
            );

        // The inode table owns the inode count. The allocator audit walks
        // current and retained file payloads, but none of its byte totals
        // feed these Pool, dataset and quota counters.
        let policy = self.filesystem.allocator_policy;
        let free_inodes = policy
            .inode_capacity
            .saturating_sub(self.filesystem.state.inodes.len() as u64);
        let ancestors = self.quota_ancestor_chain_for_parts(&[]);
        let authority_free_bytes = self
            .filesystem
            .dataset_capacity
            .free_bytes()
            .min(physical.available_bytes);
        let authority_available_bytes = self
            .filesystem
            .dataset_capacity
            .available_bytes()
            .min(physical.available_bytes);
        let quota_limited_available_bytes = self
            .state
            .quota_table
            .quota_limited_available(&ancestors, authority_available_bytes);
        // Derive dataset block counters once, then clamp them to Pool physical
        // availability below. This replaces the former stale physical mirror.
        let cs = self.filesystem.dataset_capacity.derive_statfs(
            policy.inode_capacity,
            free_inodes,
            MAX_NAME_BYTES as u32,
        );
        let grain_bytes = u64::from(cs.block_size);
        let total_bytes_limit = self
            .dataset_capacity
            .total_bytes()
            .min(policy.content_capacity_bytes)
            .min(physical.total_bytes);
        let free_blocks_limit = if grain_bytes == 0 {
            0
        } else {
            authority_free_bytes / grain_bytes
        };
        let avail_blocks_limit = if grain_bytes == 0 {
            0
        } else {
            quota_limited_available_bytes / grain_bytes
        };
        let (blocks, bfree, bavail) =
            self.clamp_statfs_blocks(cs, total_bytes_limit, free_blocks_limit, avail_blocks_limit);
        Ok(FileSystemStatfs {
            blocks,
            bfree,
            bavail,
            files: cs.total_inodes,
            ffree: cs.free_inodes,
            bsize: cs.block_size,
            namelen: cs.name_max,
            frsize: cs.block_size,
            fsid_hi: 0,
            fsid_lo: self.filesystem.pool_uuid as u32,
        })
    }

    /// The FUSE-wide barrier may reach a clean, administratively degraded
    /// owner during shutdown. Do not start a new metadata or reclaim write
    /// just to synchronize the already committed state.
    fn sync_mounted_barrier(&mut self) -> Result<()> {
        if self.mounted_mutation_quiescence_failure().is_none()
            && !self.store.pool().has_data_placement_width()?
        {
            return self.sync_retaining_reclaim_queue();
        }
        self.sync_all()
    }

    fn sync_retaining_reclaim_queue(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("synchronize underwidth mounted filesystem")?;
        if !self.filesystem.deferred_rewrite_trims.is_empty()
            || self.pending_reclaim_queue_publication()?.is_some()
        {
            return Err(FileSystemError::Unsupported {
                operation: "synchronize underwidth mounted filesystem",
                reason: "unpublished reclaim obligations require the configured redundancy width",
            });
        }
        self.store
            .pool_mut()
            .sync_all()
            .map_err(FileSystemError::from)
    }

    pub fn sync_all(&mut self) -> Result<()> {
        self.commit_if_dirty()?;
        self.store
            .pool_mut()
            .sync_all()
            .map_err(FileSystemError::from)
    }

    pub fn list_snapshots(&self) -> Vec<SnapshotSummary> {
        self.filesystem
            .state
            .snapshots
            .values()
            .map(SnapshotRecord::summary)
            .collect()
    }

    pub fn list_snapshots_checked(&self) -> Result<Vec<SnapshotSummary>> {
        self.ensure_snapshot_authority_consistent()?;
        Ok(self.list_snapshots())
    }

    pub fn snapshot_summary(&self, name: impl AsRef<str>) -> Result<SnapshotSummary> {
        let name = snapshot_name_bytes(name.as_ref())?;
        self.filesystem
            .state
            .snapshots
            .get(&name)
            .map(SnapshotRecord::summary)
            .ok_or_else(|| FileSystemError::SnapshotNotFound {
                name: String::from_utf8_lossy(&name).into_owned(),
            })
    }

    pub fn create_snapshot(&mut self, name: impl AsRef<str>) -> Result<SnapshotSummary> {
        self.ensure_mutation_allowed("create mounted filesystem snapshot")?;
        let name = snapshot_name_bytes(name.as_ref())?;
        if self.filesystem.state.snapshots.contains_key(&name) {
            return Err(FileSystemError::SnapshotAlreadyExists {
                name: String::from_utf8_lossy(&name).into_owned(),
            });
        }
        self.sync_all()?;
        let source_root = self.selected_current_root_summary()?;
        let traversal_root =
            snapshot::lifecycle_traversal_root(source_root.transaction_id, source_root.generation)?;
        self.begin_mutation("create snapshot")?; // was: let previous_state = self.filesystem.state.clone()
        let created_at_generation = self.bump_generation();
        let record = SnapshotRecord {
            name: name.clone(),
            root: source_root,
            created_at_generation,
            kind: SnapshotKind::Snapshot,
            origin: None,
            hold_count: 0,
            hold_tag: None,
        };
        let summary = record.summary();
        self.filesystem.state.snapshots.insert(name, record.clone());
        let source_dataset_path = self.mounted_dataset_path().to_string();
        let source_dataset_id = DatasetId::from_bytes(self.mounted_dataset_id());
        let authority_transition = self
            .dataset_catalog_mut()
            .and_then(|catalog| {
                snapshot::reconcile_snapshot_record_catalog_entry(
                    catalog,
                    &record,
                    &source_dataset_path,
                    source_dataset_id,
                )
            })
            .and_then(|_| {
                self.filesystem
                    .lifecycle
                    .pin_root(traversal_root)
                    .map_err(|_| FileSystemError::CorruptState {
                        reason: "snapshot authority lifecycle pin set is full",
                    })
            });
        if let Err(error) = authority_transition {
            self.rollback_mutation_delta();
            return Err(error);
        }
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        // Snapshot creation changes the canonical Pool composition, not just
        // ordinary mounted metadata.  The caller must not observe success
        // until the filesystem root, catalog entry, lifecycle pin, and typed
        // snapshot root are durably published together, even when mounted I/O
        // uses deferred commit batching.
        self.force_commit(summary)
    }

    pub(crate) fn delete_snapshot_without_deadlist(
        &mut self,
        name: impl AsRef<str>,
    ) -> Result<(SnapshotSummary, SnapshotRecord)> {
        self.ensure_mutation_allowed("delete mounted filesystem snapshot")?;
        let name = snapshot_name_bytes(name.as_ref())?;
        let record = self
            .filesystem
            .state
            .snapshots
            .get(&name)
            .cloned()
            .ok_or_else(|| FileSystemError::SnapshotNotFound {
                name: String::from_utf8_lossy(&name).into_owned(),
            })?;
        // Reject non-snapshot kinds (clones and bookmarks have separate delete paths).
        if record.kind != SnapshotKind::Snapshot {
            return Err(FileSystemError::Unsupported {
                operation: "delete snapshot",
                reason: "entry is not a snapshot; use delete-clone or delete-bookmark for clones and bookmarks",
            });
        }
        if record.hold_count > 0 {
            return Err(FileSystemError::SnapshotHeld {
                name: String::from_utf8_lossy(&name).into_owned(),
                hold_count: record.hold_count,
                hold_tag: record.hold_tag.clone(),
            });
        }
        self.ensure_snapshot_authority_consistent()?;
        self.begin_mutation("delete snapshot")?; // was: let previous_state = self.filesystem.state.clone()
        self.bump_generation();
        self.filesystem.state.snapshots.remove(&name);
        let source_dataset_path = self.mounted_dataset_path().to_string();
        let authority_transition = self.dataset_catalog_mut().and_then(|catalog| {
            snapshot::remove_snapshot_record_catalog_entry(catalog, &record, &source_dataset_path)
        });
        if let Err(error) = authority_transition {
            self.rollback_mutation_delta();
            return Err(error);
        }
        self.filesystem
            .lifecycle
            .unpin_root(snapshot::snapshot_record_traversal_root(&record)?);
        self.mark_inode_metadata_dirty(ROOT_INODE_ID);
        self.mark_dir_dirty(ROOT_INODE_ID);
        // Logical snapshot removal is an authority transition.  Publish the
        // removal before deriving deadlist work or acknowledging success so
        // reclaim never reasons from a newer in-memory generation than the
        // canonical Pool root.
        let summary = self.force_commit(record.summary())?;
        Ok((summary, record))
    }

    pub fn delete_snapshot(&mut self, name: impl AsRef<str>) -> Result<SnapshotSummary> {
        self.ensure_mutation_allowed("delete mounted filesystem snapshot")?;
        let (summary, record) = self.delete_snapshot_without_deadlist(name)?;
        self.enqueue_released_snapshot_deadlist(&record)?;
        Ok(summary)
    }

    pub fn rollback_to_snapshot(
        &mut self,
        name: impl AsRef<str>,
    ) -> Result<SnapshotRollbackReport> {
        self.ensure_mutation_allowed("rollback mounted filesystem to snapshot")?;
        self.ensure_snapshot_authority_consistent()?;
        let name = snapshot_name_bytes(name.as_ref())?;
        let snapshot = self
            .filesystem
            .state
            .snapshots
            .get(&name)
            .cloned()
            .ok_or_else(|| FileSystemError::SnapshotNotFound {
                name: String::from_utf8_lossy(&name).into_owned(),
            })?;
        if !snapshot::snapshot_record_retains_data(&snapshot) {
            return Err(FileSystemError::Unsupported {
                operation: "rollback snapshot",
                reason: "rollback target must be a data-retaining snapshot or clone",
            });
        }
        self.ensure_snapshot_record_authority(&snapshot)?;
        // State-replacement operation: clone the old state as fallback,
        // then use the incremental loader to only reload changed inodes.
        let previous_state = self.filesystem.state.clone();
        let root = root_commit_from_summary(&snapshot.root);
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        let mut restored = if dataset_id == tidefs_pool_runtime::ROOT_DATASET_ID {
            load_state_from_transaction_incremental(
                self.store.pool_mut().raw_primary_store_mut(),
                &root,
                self.filesystem.root_authentication_key,
                &previous_state,
            )?
        } else {
            load_state_from_transaction_pool_for_dataset(
                self.store.pool_mut(),
                dataset_id,
                &root,
                self.filesystem.root_authentication_key,
            )?
        };
        restored.snapshots = previous_state.snapshots.clone();
        restored.set_inode_authority_next_inode_id(
            restored
                .next_inode_id_raw()
                .max(previous_state.next_inode_id_raw()),
        );
        restored.generation = next_generation_after(previous_state.generation);
        let restored_capacity = Self::capacity_authority_from_committed_content(
            &self.store,
            self.filesystem.allocator_policy.content_capacity_bytes,
            &mut restored,
        )?;
        let report = SnapshotRollbackReport {
            spec: LOCAL_SNAPSHOT_ROLLBACK_SPEC,
            snapshot: snapshot.summary(),
            generation_before: previous_state.generation,
            restored_source_generation: snapshot.root.generation,
            published_generation: restored.generation,
            snapshot_catalog_entries: restored.snapshots.len(),
            production_fsck_required: false,
        };
        self.begin_mutation("rollback mounted filesystem to snapshot")?;
        self.snapshot_write_buffers_for_rollback();
        self.filesystem.inode_cache.borrow_mut().clear();
        self.filesystem
            .authenticated_content_allocation_cache
            .invalidate();
        self.filesystem.state = restored;
        self.filesystem.dataset_capacity = restored_capacity;
        // Clear stale write buffers so queued overwrites do not corrupt the restored state.
        self.filesystem.write_buffers.clear();
        self.filesystem.buffered_space.clear();
        self.mark_all_state_dirty();
        self.commit_state_replacement(previous_state, report)
    }

    #[cfg(feature = "replication-io")]
    pub fn export_changed_records(&mut self) -> Result<ChangedRecordExport> {
        self.ensure_mutation_allowed("export mounted changed records")?;
        if self.filesystem.mounted_dataset_id != *tidefs_pool_runtime::ROOT_DATASET_ID.as_bytes() {
            return Err(FileSystemError::Unsupported {
                operation: "export named filesystem changed records",
                reason: "cross-dataset send/receive key translation is not defined; refusing to export physical dataset-scoped object keys",
            });
        }
        self.ensure_snapshot_authority_consistent()?;
        self.sync_all()?;
        let current_root = self.selected_current_root_summary()?;
        export_changed_records_from_root(
            self.store.pool_mut(),
            &current_root,
            &self.filesystem.state,
            self.filesystem.root_authentication_key,
            self.filesystem.placement_epoch,
        )
    }

    /// Export only objects changed between two committed roots for efficient
    /// incremental replication.  The `from_root` identifies the baseline that
    /// the receiver must already possess; only new or modified objects are
    /// included in the stream.
    ///
    /// This mirrors ZFS `zfs send -i <base> <target>`.
    #[cfg(feature = "replication-io")]
    pub fn export_incremental_changed_records(
        &mut self,
        from_root: &CommittedRootSummary,
    ) -> Result<ChangedRecordExport> {
        self.ensure_mutation_allowed("export mounted incremental changed records")?;
        if self.filesystem.mounted_dataset_id != *tidefs_pool_runtime::ROOT_DATASET_ID.as_bytes() {
            return Err(FileSystemError::Unsupported {
                operation: "export named filesystem incremental changed records",
                reason: "cross-dataset send/receive key translation is not defined; refusing to export physical dataset-scoped object keys",
            });
        }
        self.ensure_snapshot_authority_consistent()?;
        self.sync_all()?;
        let to_root = self.selected_current_root_summary()?;
        export_incremental_changed_records(
            self.store.pool_mut(),
            from_root,
            &to_root,
            &self.filesystem.state,
            self.filesystem.root_authentication_key,
            self.filesystem.placement_epoch,
        )
    }

    /// Export the current filesystem state as a VFSSEND2-encoded stream.
    ///
    /// This is the VFSSEND2 counterpart to [`export_changed_records`].
    /// It converts the internal changed-record data into the canonical
    /// VFSSEND2 wire format via [`tidefs_send_stream::SendBuilder`].
    ///
    /// Callers must supply the pool and dataset identifiers for the
    /// stream header. The returned bytes are a fully-encoded VFSSEND2
    /// stream suitable for transport or storage.
    ///
    /// [`export_changed_records`]: Self::export_changed_records
    #[cfg(feature = "replication-io")]
    pub fn export_vfssend2(
        &mut self,
        pool_id: tidefs_send_stream::Id128,
        dataset_id: tidefs_send_stream::Id128,
    ) -> Result<Vec<u8>> {
        let export = self.export_changed_records()?;
        crate::vfssend2_bridge::export_vfssend2_from_changed_records(&export, pool_id, dataset_id)
    }
    /// Export an incremental delta between the given base root and the
    /// current filesystem state as a VFSSEND2-encoded stream.
    ///
    /// This is the VFSSEND2 counterpart to
    /// [`export_incremental_changed_records`]. It converts the internal
    /// changed-record delta into the canonical VFSSEND2 wire format via
    /// [`tidefs_send_stream::SendBuilder::incremental`].
    ///
    /// Only objects changed between `from_root` and the current root are
    /// included. Callers must supply the pool and dataset identifiers.
    ///
    /// [`export_incremental_changed_records`]: Self::export_incremental_changed_records
    #[cfg(feature = "replication-io")]
    pub fn export_incremental_vfssend2(
        &mut self,
        pool_id: tidefs_send_stream::Id128,
        dataset_id: tidefs_send_stream::Id128,
        from_root: &CommittedRootSummary,
    ) -> Result<Vec<u8>> {
        let export = self.export_incremental_changed_records(from_root)?;
        crate::vfssend2_bridge::export_incremental_vfssend2_from_changed_records(
            &export, pool_id, dataset_id,
        )
    }

    #[cfg(feature = "replication-io")]
    pub fn receive_changed_records_into_empty_root(
        root: impl AsRef<Path>,
        options: StoreOptions,
        export: &ChangedRecordExport,
    ) -> Result<ChangedRecordImportReport> {
        Self::receive_changed_records_into_empty_root_with_root_authentication_key(
            root,
            options,
            export,
            default_root_authentication_key()?,
            [0; 16],
            [0; 16],
            None,
        )
    }

    #[cfg(feature = "replication-io")]
    pub fn receive_changed_records_into_empty_root_with_root_authentication_key(
        root: impl AsRef<Path>,
        options: StoreOptions,
        export: &ChangedRecordExport,
        root_authentication_key: RootAuthenticationKey,
        target_pool_uuid: Id128,
        target_dataset_uuid: Id128,
        authorization: Option<&CrossPoolReceiveAuthorization>,
    ) -> Result<ChangedRecordImportReport> {
        receive_changed_records_into_empty_root(
            root.as_ref(),
            options,
            export,
            root_authentication_key,
            target_pool_uuid,
            target_dataset_uuid,
            authorization,
        )
    }

    /// Receive an incremental changed-record stream into an existing filesystem
    /// that already contains the base snapshot.
    #[cfg(feature = "replication-io")]
    pub fn receive_incremental_changed_records(
        root: impl AsRef<Path>,
        options: StoreOptions,
        export: &ChangedRecordExport,
    ) -> Result<ChangedRecordImportReport> {
        Self::receive_incremental_changed_records_with_root_authentication_key(
            root,
            options,
            export,
            default_root_authentication_key()?,
            [0; 16],
            [0; 16],
            None,
            None,
        )
    }

    /// Receive an incremental changed-record stream with a custom root
    /// authentication key and optional merge plan for conflicting targets.
    ///
    /// When `merge_plan` is `Some`, the receive path follows per-object
    /// decisions (keep-local, keep-remote) instead of failing closed on
    /// conflicting non-empty targets.  See
    /// `docs/RECEIVE_MERGE_PLANNER_DESIGN.md` §5.1 item 4.
    #[cfg(feature = "replication-io")]
    #[allow(clippy::too_many_arguments)]
    pub fn receive_incremental_changed_records_with_root_authentication_key(
        root: impl AsRef<Path>,
        options: StoreOptions,
        export: &ChangedRecordExport,
        root_authentication_key: RootAuthenticationKey,
        target_pool_uuid: Id128,
        target_dataset_uuid: Id128,
        authorization: Option<&CrossPoolReceiveAuthorization>,
        merge_plan: Option<&crate::receive_merge_planner::ReceiveMergePlan>,
    ) -> Result<ChangedRecordImportReport> {
        receive_incremental_changed_records(
            root.as_ref(),
            options,
            export,
            root_authentication_key,
            target_pool_uuid,
            target_dataset_uuid,
            authorization,
            merge_plan,
        )
    }

    pub fn lookup(&self, path: impl AsRef<str>) -> Result<InodeId> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        self.resolve_parts(&parts, path)
    }

    pub fn stat_path(&self, path: impl AsRef<str>) -> Result<InodeRecord> {
        self.stat(path)
    }

    pub fn stat(&self, path: impl AsRef<str>) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.inode(inode_id)
    }

    pub fn stat_attr(&self, path: impl AsRef<str>) -> Result<InodeAttr> {
        self.stat(path).map(|record| self.inode_attr(&record))
    }

    /// Apply a [`SetAttr`] mask to an inode's metadata fields (mode, uid, gid,
    /// timestamps) through the filesystem's mutation machinery and return
    /// the updated [`InodeAttr`]. The change persists across remount.
    ///
    /// Size changes are handled separately by the file-content path
    /// (truncate/extend) and are not applied here even when `FATTR_SIZE`
    /// is set in the mask.
    pub fn set_attr(&mut self, ino: u64, set: &SetAttr) -> std::result::Result<InodeAttr, Errno> {
        self.ensure_mutation_allowed("set inode attributes")
            .map_err(|_| Errno::EIO)?;
        fuse_setattr::engine_setattr(self, ino, set).map_err(|e| e.to_errno())
    }

    pub fn list_dir(&self, path: impl AsRef<str>) -> Result<Vec<NamespaceEntry>> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let inode = self.inode(inode_id)?;
        if !inode.is_directory() {
            return Err(FileSystemError::NotDirectory {
                path: path.to_string(),
            });
        }
        let directory = self.directory(inode_id, path)?;
        Ok(directory.values().cloned().collect())
    }

    pub fn list_dir_owned(&self, path: impl AsRef<str>) -> Result<Vec<OwnedDirEntry>> {
        let entries = self.list_dir(path)?;
        Ok(entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| entry.to_owned_dir_entry(idx as u64 + 1))
            .collect())
    }

    // ── Inode-level accessors for namespace persistence bridging ─────

    /// Look up an inode record by ID.
    pub fn get_inode_by_id(&self, id: InodeId) -> Option<&InodeRecord> {
        self.filesystem.state.inodes.get(&id)
    }

    pub(crate) fn inode_id_is_allocated(&self, id: InodeId) -> bool {
        id == ROOT_INODE_ID || self.filesystem.state.known_inode_ids.contains(&id)
    }

    /// Return the next inode ID that will be allocated.
    pub fn next_inode_id(&self) -> InodeId {
        self.filesystem.state.next_inode_id()
    }

    /// Return the current filesystem generation.
    pub fn generation(&self) -> u64 {
        self.filesystem.state.generation
    }

    /// Allocate a new inode ID and insert a record.
    pub fn alloc_inode_id(&mut self, mut record: InodeRecord) -> Result<InodeId> {
        self.ensure_mutation_allowed("allocate namespace inode")?;
        let id = self.allocate_inode_id();
        record.inode_id = id;
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(id, record);
        Ok(id)
    }

    /// Free an inode by ID. Returns true if the inode existed.
    pub fn free_inode_id(&mut self, id: InodeId) -> Result<bool> {
        self.ensure_mutation_allowed("free namespace inode")?;
        Ok(Arc::make_mut(&mut self.filesystem.state.inodes)
            .remove(&id)
            .is_some())
    }

    /// Replace an existing inode record.
    pub fn update_inode_record(&mut self, id: InodeId, record: InodeRecord) -> Result<()> {
        self.ensure_mutation_allowed("update namespace inode")?;
        let Some(existing) = self.filesystem.state.inodes.get(&id) else {
            return Err(FileSystemError::NotFound {
                path: format!("inode:{}", id.0),
            });
        };
        if existing == &record {
            return Ok(());
        }
        self.mark_inode_metadata_dirty(id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(id, record);
        self.filesystem.inode_cache.borrow_mut().invalidate(id);
        Ok(())
    }

    /// Insert an inode record at a specific ID (without allocating).
    /// Used by the namespace persistence bridge.
    pub fn insert_inode_at(&mut self, id: InodeId, record: InodeRecord) -> Result<()> {
        self.ensure_mutation_allowed("insert namespace inode")?;
        self.filesystem.state.observe_explicit_inode_id(id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(id, record);
        self.mark_inode_metadata_dirty(id);
        Ok(())
    }

    // ── Directory-level accessors for namespace persistence bridging ────

    /// List all entries in a directory by inode ID.
    pub fn list_dir_by_inode(&self, parent_id: InodeId) -> Result<Vec<NamespaceEntry>> {
        self.filesystem
            .state
            .directories
            .get(&parent_id)
            .map(|dir| dir.values().cloned().collect())
            .ok_or(FileSystemError::NotFound {
                path: format!("dir-inode:{}", parent_id.0),
            })
    }

    /// List a bounded window of entries in a directory by inode ID.
    pub fn list_dir_by_inode_window(
        &self,
        parent_id: InodeId,
        offset: u64,
        limit: usize,
    ) -> Result<(Vec<NamespaceEntry>, bool)> {
        let directory =
            self.filesystem
                .state
                .directories
                .get(&parent_id)
                .ok_or(FileSystemError::NotFound {
                    path: format!("dir-inode:{}", parent_id.0),
                })?;
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let mut iter = directory.values().skip(start);
        let mut entries = Vec::with_capacity(limit.min(directory.len().saturating_sub(start)));
        for entry in iter.by_ref().take(limit) {
            entries.push(entry.clone());
        }
        let has_more = iter.next().is_some();
        Ok((entries, has_more))
    }

    pub(crate) fn dir_entry_by_inode(
        &self,
        parent_id: InodeId,
        name: &[u8],
        path: &str,
    ) -> Result<Option<NamespaceEntry>> {
        validate_name(name)?;
        if let Some(dir) = self.filesystem.state.directories.get(&parent_id) {
            return Ok(dir.get(name).cloned());
        }
        self.with_cold_directory(parent_id, path, |directory| directory.get(name).cloned())
    }

    /// Find the parent directory that contains a real entry for `child_id`.
    pub fn parent_dir_for_inode(&self, child_id: InodeId) -> Option<InodeId> {
        if child_id == ROOT_INODE_ID {
            return Some(ROOT_INODE_ID);
        }

        self.filesystem
            .state
            .directories
            .iter()
            .find_map(|(parent_id, entries)| {
                entries
                    .values()
                    .any(|entry| {
                        entry.inode_id == child_id
                            && entry.name.as_slice() != b"."
                            && entry.name.as_slice() != b".."
                    })
                    .then_some(*parent_id)
            })
    }

    /// Insert a directory entry by inode ID.
    pub fn insert_dir_entry(
        &mut self,
        parent_id: InodeId,
        name: Vec<u8>,
        entry: NamespaceEntry,
    ) -> Result<()> {
        self.ensure_mutation_allowed("insert namespace directory entry")?;
        let old_was_child_dir = self
            .state
            .directories
            .get(&parent_id)
            .and_then(|directory| directory.get(&name))
            .is_some_and(NamespaceEntry::carries_child_namespace);
        let new_is_child_dir = entry.carries_child_namespace();
        let tick = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let entry_inode = entry.inode_id;
        self.insert_directory_entry(parent_id, name, entry, tick)?;
        self.update_parent_metadata_timestamps(parent_id, tick);
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);
        self.mark_inode_metadata_dirty(entry_inode);
        if old_was_child_dir != new_is_child_dir {
            if let Some(parent) =
                Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&parent_id)
            {
                if new_is_child_dir {
                    parent.nlink = parent.nlink.saturating_add(1);
                } else {
                    parent.nlink = parent.nlink.saturating_sub(1).max(2);
                }
            }
        }
        Ok(())
    }

    /// Remove a directory entry by inode ID and name.
    pub fn remove_dir_entry(&mut self, parent_id: InodeId, name: &[u8]) -> Result<()> {
        self.ensure_mutation_allowed("remove namespace directory entry")?;
        let removed_was_child_dir = self
            .state
            .directories
            .get(&parent_id)
            .and_then(|directory| directory.get(name))
            .is_some_and(NamespaceEntry::carries_child_namespace);
        let tick = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        self.remove_directory_entry(parent_id, name, tick)?;
        self.update_parent_metadata_timestamps(parent_id, tick);
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);
        if removed_was_child_dir {
            if let Some(parent) =
                Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&parent_id)
            {
                parent.nlink = parent.nlink.saturating_sub(1).max(2);
            }
        }
        Ok(())
    }

    /// Check whether a directory inode exists in the state.
    pub fn dir_exists(&self, parent_id: InodeId) -> bool {
        self.filesystem.state.directories.contains_key(&parent_id)
    }

    /// Initialize a new empty directory by inode ID.
    pub fn init_dir_by_inode(&mut self, dir_id: InodeId) -> Result<()> {
        self.ensure_mutation_allowed("initialize namespace directory")?;
        self.mark_dir_dirty(dir_id);
        self.mark_inode_metadata_dirty(dir_id);
        Arc::make_mut(&mut self.filesystem.state.directories)
            .entry(dir_id)
            .or_default();
        Ok(())
    }

    pub fn create_dir(&mut self, path: impl AsRef<str>, permissions: u32) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("create directory")?;
        let path = path.as_ref();
        let (parent_id, name) = self.resolve_parent_and_name(path)?;
        if self.dir_entry_by_inode(parent_id, &name, path)?.is_some() {
            return Err(FileSystemError::AlreadyExists {
                path: path.to_string(),
            });
        }
        self.ensure_inode_capacity_for_new_inode()?;

        // --- POSIX ACL default inheritance (Phase 6) ---
        // POSIX_ACL_INHERITANCE_SPEC: gate anchor checked by
        // tidefs-xtask check-posix-acl-inheritance.
        // When this comment is present alongside default_acl_inheritance_for_parent
        // in both create_dir and create_file_like, the inheritance gate passes.
        //
        // Read parent's default ACL before beginning the mutation so the
        // child's xattrs can be populated atomically within the same commit_group.
        const ACL_DEFAULT: &[u8] = b"system.posix_acl_default";
        let parent_default_acl_entries: Option<tidefs_posix_acl::PosixAcl> = self
            .inode_record_only(parent_id)?
            .xattrs
            .get(ACL_DEFAULT)
            .and_then(|raw| tidefs_posix_acl::decode_posix_acl_xattr(raw).ok());

        self.begin_mutation("create directory")?; // was: let previous_state = self.filesystem.state.clone()
                                                  // Re-verify parent exists after lock acquisition
        if !self.filesystem.state.inodes.contains_key(&parent_id) {
            self.rollback_mutation_delta();
            return Err(FileSystemError::NotFound {
                path: path.to_string(),
            });
        }
        let tick = self.bump_generation();
        let inode_id = self.allocate_inode_id();
        let generation = Generation::new(tick);
        let mut new_mode = mode_for_kind(NodeKind::Dir, permissions);
        let mut xattrs = BTreeMap::new();
        if let Some(ref acl_entries) = parent_default_acl_entries {
            for (name, value) in tidefs_posix_acl::default_acl_inheritance_for_parent(
                acl_entries,
                new_mode,
                true, // is_directory
            ) {
                if name == b"system.posix_acl_access" {
                    if let Ok(access_acl) = tidefs_posix_acl::decode_posix_acl_xattr(&value) {
                        new_mode =
                            tidefs_posix_acl::posix_mode_from_access_acl(&access_acl, new_mode);
                    }
                }
                xattrs.insert(name.to_vec(), value);
            }
        }
        let record = InodeRecord {
            rdev: 0,
            inode_id,
            generation,
            facets: NodeKind::Dir.to_facets(),
            mode: new_mode,
            uid: 0,
            gid: 0,
            nlink: 2,
            size: 0,
            data_version: tick,
            metadata_version: tick,
            posix_time: PosixTimeRecord::now(),
            xattrs,
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        };
        let entry = NamespaceEntry {
            name: name.clone(),
            inode_id,
            generation,
            facets: NodeKind::Dir.to_facets(),
            mode: new_mode,
        };
        // ── Intent-log: record mkdir before mutation for crash recovery ──
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Mkdir {
                    parent: parent_id.get(),
                    name: name.clone(),
                    mode: new_mode,
                    ino: inode_id.get(),
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });

        // Capture old state in mutation delta BEFORE mutating
        self.mark_inode_metadata_dirty(inode_id);
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, record.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        Arc::make_mut(&mut self.filesystem.state.directories).insert(inode_id, BTreeMap::new());
        if let Err(err) = self.insert_directory_entry(parent_id, name, entry, tick) {
            self.rollback_mutation_delta();
            return Err(err);
        }
        self.update_parent_metadata_for_subdir_add(parent_id, tick);
        self.commit_mutation(record)
    }

    pub fn create_file(&mut self, path: impl AsRef<str>, permissions: u32) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("create file")?;
        self.create_file_like(path.as_ref(), NodeKind::File, permissions, &[])
    }

    pub fn create_symlink(
        &mut self,
        path: impl AsRef<str>,
        target: impl AsRef<[u8]>,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("create symbolic link")?;
        let target = target.as_ref();
        let path = path.as_ref();

        // ── Namespace-level pre-check (reuse namespace module) ──────
        let _pre = crate::namespace::symlink::pre_check(
            &self.filesystem.state.inodes,
            &self.filesystem.state.directories,
            target,
            path,
        )?;
        // pre_check validates: target non-empty, path not root,
        // parent exists and is directory, name not already in use.

        if target.contains(&0) {
            return Err(FileSystemError::InvalidName {
                name: target.to_vec(),
                reason: "symlink target contains a NUL byte",
            });
        }
        self.create_file_like(path, NodeKind::Symlink, DEFAULT_SYMLINK_PERMISSIONS, target)
    }

    pub fn link_file(
        &mut self,
        existing_path: impl AsRef<str>,
        new_path: impl AsRef<str>,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("create hard link")?;
        let existing_path = existing_path.as_ref();
        let new_path = new_path.as_ref();

        // ── Namespace-level pre-check (reuse namespace module) ──────
        let pre = crate::namespace::link::pre_check(
            &self.filesystem.state.inodes,
            &self.filesystem.state.directories,
            existing_path,
            new_path,
        )
        .map_err(Self::hard_link_public_error)?;
        let inode_id = pre.target_inode_id;
        let parent_id = pre.new_parent_id;
        let name = pre.new_name;

        self.link_file_by_inode(inode_id, parent_id, &name, new_path)
    }

    pub(crate) fn link_file_by_inode(
        &mut self,
        inode_id: InodeId,
        parent_id: InodeId,
        name: &[u8],
        path_for_error: &str,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("create hard link by inode")?;
        validate_name(name)?;
        if self
            .dir_entry_by_inode(parent_id, name, path_for_error)?
            .is_some()
        {
            return Err(FileSystemError::AlreadyExists {
                path: path_for_error.to_string(),
            });
        }

        self.flush_write_buffer(inode_id)?;
        let source_record = self.inode(inode_id)?.clone();
        // Extra guard: only regular files supported in this MVP.
        if source_record.kind() != NodeKind::File {
            return Err(FileSystemError::Unsupported {
                operation: "hard link",
                reason: "this MVP only hard-links regular files",
            });
        }
        self.begin_mutation("create hard link")?;
        // Re-verify parent exists after lock acquisition
        if !self.filesystem.state.inodes.contains_key(&parent_id) {
            self.rollback_mutation_delta();
            return Err(FileSystemError::NotFound {
                path: path_for_error.to_string(),
            });
        }
        let tick = self.bump_generation();
        // Intent-log: record hard link before mutation
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::HardLink {
                    ino: inode_id.get(),
                    new_parent: parent_id.get(),
                    new_name: name.to_vec(),
                },
                0,
            );
        });
        // Capture every changed record before the namespace mutation so a
        // pre-publication commit failure restores the failed link syscall.
        self.mark_inode_metadata_dirty(inode_id);
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);
        let mut updated = source_record.clone();
        updated.nlink = updated.nlink.saturating_add(1);
        updated.posix_time.ctime_ns = Self::next_metadata_ctime_ns(updated.posix_time.ctime_ns);
        updated.metadata_version = tick;
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, updated.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        let entry = NamespaceEntry {
            name: name.to_vec(),
            inode_id,
            generation: updated.generation,
            facets: updated.facets,
            mode: updated.mode,
        };
        if let Err(err) = self.insert_directory_entry(parent_id, name.to_vec(), entry, tick) {
            self.rollback_mutation_delta();
            return Err(err);
        }
        self.update_parent_metadata_timestamps(parent_id, tick);
        let _ = self.queue_orphan_marker_retirement(inode_id)?;
        self.commit_mutation(updated)
    }

    /// Create a reflink clone of a regular file.
    ///
    /// With dedup enabled, shares content chunks with the source via
    /// content-addressed redirects. With dedup disabled, re-encodes source
    /// chunks for the destination inode/version. This is the storage-level
    /// primitive that powers `FICLONE` / `copy_file_range` same-filesystem
    /// reflink and snapshot-clone writable forks.
    ///
    /// The new file inherits the source's size, permissions, ownership, and
    /// extended attributes.  It is a fully independent inode with its own
    /// link count, generation, and data version.
    pub fn reflink_file(
        &mut self,
        source_path: impl AsRef<str>,
        dest_path: impl AsRef<str>,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("reflink file")?;
        let source_path = source_path.as_ref();
        let dest_path = dest_path.as_ref();

        // Resolve source inode
        let source_parts = parse_absolute_path(source_path)?;
        let source_inode_id = self.resolve_parts(&source_parts, source_path)?;
        let source_record = self.inode(source_inode_id)?.clone();

        if source_record.kind() != NodeKind::File {
            if source_record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: source_path.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: source_path.to_string(),
                kind: source_record.kind(),
            });
        }

        // Resolve destination
        let (parent_id, name) = self.resolve_parent_and_name(dest_path)?;
        if self.directory(parent_id, dest_path)?.contains_key(&name) {
            return Err(FileSystemError::AlreadyExists {
                path: dest_path.to_string(),
            });
        }

        // Quota preflight: same space cost as a regular file of this size.
        let inode_ancestors = self.quota_ancestors_for_parent(parent_id);
        let delta_bytes = crate::quota::allocation_grains_for_len(source_record.size);
        let pool_free = self.pool_free_bytes_for_quota();
        let decision = self.filesystem.state.quota_table.check_delta(
            &inode_ancestors,
            delta_bytes,
            1,
            pool_free,
        );
        if decision.is_refusal() {
            return Err(FileSystemError::from(decision));
        }

        // Capacity planning: reserve inode + per-inode chunk redirect entries.
        self.ensure_inode_capacity_for_new_inode()?;
        let planned_tick = next_generation_after(self.filesystem.state.generation);
        let planned_inode_id = InodeId::new(next_allocated_inode_id(&self.filesystem.state));
        let dest_record = InodeRecord {
            rdev: 0,
            inode_id: planned_inode_id,
            generation: Generation::new(planned_tick),
            facets: NodeKind::File.to_facets(),
            mode: source_record.mode,
            uid: source_record.uid,
            gid: source_record.gid,
            nlink: 1,
            size: source_record.size,
            data_version: planned_tick,
            metadata_version: planned_tick,
            posix_time: PosixTimeRecord::now(),
            xattrs: source_record.xattrs.clone(),
            dir_storage_kind: source_record.dir_storage_kind,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        };

        let (planned_entries, allocation_bytes, materialized_bytes) =
            self.reflink_clone_content_plan(source_inode_id, &source_record, &dest_record)?;
        #[cfg(feature = "policy-observation")]
        let new_blocks = allocation_bytes / content_chunk_size() as u64;
        #[cfg(feature = "policy-observation")]
        self.ensure_obligation_capacity("staging_dirty", new_blocks, Some(planned_inode_id))?;
        self.ensure_content_capacity_with_planned_inode(None, planned_entries)?;

        self.begin_mutation("reflink file")?; // was: let previous_state = self.filesystem.state.clone()
                                              // Re-verify dest parent exists after lock acquisition.
        if !self.filesystem.state.inodes.contains_key(&parent_id) {
            self.rollback_mutation_delta();
            return Err(FileSystemError::NotFound {
                path: dest_path.to_string(),
            });
        }
        let tick = self.bump_generation();
        let inode_id = self.allocate_inode_id();
        debug_assert_eq!(tick, planned_tick);
        debug_assert_eq!(inode_id, planned_inode_id);
        if let Err(err) =
            self.account_new_file_content(inode_id, materialized_bytes, allocation_bytes, tick)
        {
            self.rollback_mutation_delta();
            return Err(err);
        }

        // Zero-copy reflink: store dedup redirects at destination chunk keys.
        let result = {
            let mut dedup = self.filesystem.dedup_index.borrow_mut();
            let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
            let pool_store = self.store.pool_mut().pool_store_mut();
            let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
            reflink_chunked_content(
                self.filesystem.dedup_enabled,
                &mut content_store,
                source_inode_id,
                &source_record,
                &dest_record,
                &mut dedup,
                &self.filesystem.content_compression_policy,
            )
        };
        if let Err(err) = result {
            self.rollback_mutation_delta();
            return Err(err);
        }
        if let Err(err) = self.record_file_content_extents_from_layout(inode_id, &dest_record) {
            self.rollback_mutation_delta();
            return Err(err);
        }

        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, dest_record.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        let entry = NamespaceEntry {
            name: name.clone(),
            inode_id,
            generation: dest_record.generation,
            facets: NodeKind::File.to_facets(),
            mode: dest_record.mode,
        };
        if let Err(err) = self.insert_directory_entry(parent_id, name, entry, tick) {
            self.rollback_mutation_delta();
            return Err(err);
        }
        self.update_parent_metadata_timestamps(parent_id, tick);

        self.mark_inode_content_dirty(inode_id);
        self.mark_inode_metadata_dirty(inode_id);
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);

        let record = self.commit_mutation(dest_record)?;
        self.filesystem
            .state
            .quota_table
            .apply_delta(&inode_ancestors, delta_bytes, 1);
        Ok(record)
    }

    #[cfg(feature = "policy-observation")]
    fn read_serving_scope_for_local_read(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        requested_len: u64,
    ) -> StorageIntentObjectScope {
        let mut object_id = [0_u8; 32];
        object_id[0..8].copy_from_slice(&inode_id.get().to_le_bytes());
        object_id[8..16].copy_from_slice(&record.data_version.to_le_bytes());
        object_id[16..24].copy_from_slice(&record.size.to_le_bytes());

        let range_len = if offset >= record.size {
            0
        } else {
            record.size.saturating_sub(offset).min(requested_len)
        };

        StorageIntentObjectScope {
            dataset_id: StorageIntentDomainId(self.filesystem.mounted_dataset_id),
            object_id: StorageIntentEvidenceId(object_id),
            range_start: offset,
            range_len,
            generation: record.data_version,
        }
    }

    #[cfg(feature = "policy-observation")]
    fn project_local_read_serving_input(
        &self,
        mut input: ReadServingDecisionInput,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        requested_len: u64,
    ) -> ReadServingDecisionInput {
        input.candidate.policy_id = input.policy.policy_id;
        input.candidate.policy_revision = input.policy.policy_revision;
        input.candidate.scope =
            self.read_serving_scope_for_local_read(inode_id, record, offset, requested_len);

        if matches!(
            input.candidate.source_class,
            StorageIntentReadSourceClass::Unknown
        ) {
            input.candidate.source_class = StorageIntentReadSourceClass::LocalPlacementReceipt;
        }
        if input.candidate.object_generation == 0 {
            input.candidate.object_generation = record.data_version;
        }
        if input.candidate.namespace_generation == 0 {
            input.candidate.namespace_generation = self
                .state
                .generation
                .max(record.metadata_version)
                .max(record.generation.get());
        }
        if input.candidate.layout_generation == 0 {
            input.candidate.layout_generation = record.data_version;
        }
        if input.candidate.cache_anchor_generation == 0 {
            input.candidate.cache_anchor_generation = record.data_version;
        }
        if input.candidate.cache_fence_generation == 0 {
            input.candidate.cache_fence_generation = record.data_version;
        }
        if input.candidate.freshness_frontier_ms == 0 {
            input.candidate.freshness_frontier_ms =
                input.evidence_query_snapshot.freshness_frontier_ms;
        }

        input
    }

    #[cfg(feature = "policy-observation")]
    fn read_serving_decision_allows_bytes(decision: &ReadServingDecisionRecord) -> bool {
        decision.refusal == StorageIntentRefusalReason::None
            && matches!(
                decision.decision_state,
                ReadServingDecisionState::Available
                    | ReadServingDecisionState::CacheOnly
                    | ReadServingDecisionState::ServingTrial
                    | ReadServingDecisionState::DegradedVisible
            )
    }

    #[cfg(feature = "policy-observation")]
    pub fn read_file_with_read_serving(
        &self,
        path: impl AsRef<str>,
        decision_input: ReadServingDecisionInput,
    ) -> Result<ReadServingRuntimeRead> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let record = self.inode(inode_id)?;
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: path.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: path.to_string(),
                kind: record.kind(),
            });
        }

        let input = self.project_local_read_serving_input(
            decision_input,
            inode_id,
            &record,
            0,
            record.size,
        );
        let decision = read_serving_decide(input);
        if !Self::read_serving_decision_allows_bytes(&decision) {
            return Ok(ReadServingRuntimeRead {
                decision,
                bytes: None,
            });
        }

        Ok(ReadServingRuntimeRead {
            decision,
            bytes: Some(self.read_content(inode_id, &record)?),
        })
    }

    #[allow(clippy::result_large_err)]
    #[cfg(feature = "policy-observation")]
    pub fn read_file_with_required_read_serving(
        &self,
        path: impl AsRef<str>,
        decision_input: ReadServingDecisionInput,
    ) -> Result<Vec<u8>> {
        self.read_file_with_read_serving(path, decision_input)?
            .into_bytes()
    }

    #[cfg(feature = "policy-observation")]
    pub fn read_file_range_with_read_serving(
        &self,
        path: impl AsRef<str>,
        offset: u64,
        length: usize,
        decision_input: ReadServingDecisionInput,
    ) -> Result<ReadServingRuntimeRead> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let record = self.inode(inode_id)?;
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: path.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: path.to_string(),
                kind: record.kind(),
            });
        }

        let requested_len = u64::try_from(length).unwrap_or(u64::MAX);
        let input = self.project_local_read_serving_input(
            decision_input,
            inode_id,
            &record,
            offset,
            requested_len,
        );
        let decision = read_serving_decide(input);
        if !Self::read_serving_decision_allows_bytes(&decision) {
            return Ok(ReadServingRuntimeRead {
                decision,
                bytes: None,
            });
        }

        Ok(ReadServingRuntimeRead {
            decision,
            bytes: Some(self.read_content_range(inode_id, &record, offset, length)?),
        })
    }

    #[allow(clippy::result_large_err)]
    #[cfg(feature = "policy-observation")]
    pub fn read_file_range_with_required_read_serving(
        &self,
        path: impl AsRef<str>,
        offset: u64,
        length: usize,
        decision_input: ReadServingDecisionInput,
    ) -> Result<Vec<u8>> {
        self.read_file_range_with_read_serving(path, offset, length, decision_input)?
            .into_bytes()
    }

    pub fn read_file(&self, path: impl AsRef<str>) -> Result<Vec<u8>> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.read_file_by_inode_with_target(inode_id, path)
    }

    fn read_file_by_inode_with_target(&self, inode_id: InodeId, target: &str) -> Result<Vec<u8>> {
        let record = self.inode(inode_id)?;
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        self.read_content(inode_id, &record)
    }

    pub fn read_file_range(
        &self,
        path: impl AsRef<str>,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.read_file_range_by_inode_with_target(inode_id, path, offset, length)
    }

    pub(crate) fn read_file_range_by_inode(
        &self,
        inode_id: InodeId,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        self.read_file_range_by_inode_with_target(
            inode_id,
            &format!("inode:{}", inode_id.get()),
            offset,
            length,
        )
    }

    fn read_file_range_by_inode_with_target(
        &self,
        inode_id: InodeId,
        target: &str,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        let record = self.inode(inode_id)?;
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        self.read_content_range(inode_id, &record, offset, length)
    }

    /// Record a copy_file_range intent-log entry for crash-recovery replay.
    ///
    /// The caller is responsible for performing the actual copy.  This method
    /// only writes the intent-log record so that crash recovery can verify or
    /// redo the copy after a crash.
    pub fn record_copy_file_range_intent(&mut self, intent: CopyFileRangeIntent) -> Result<()> {
        self.ensure_mutation_allowed("record copy-file-range intent")?;
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::CopyFileRange {
                    src_ino: intent.src_ino.get(),
                    src_fh: intent.src_fh,
                    dst_ino: intent.dst_ino.get(),
                    dst_fh: intent.dst_fh,
                    src_offset: intent.src_offset,
                    dst_offset: intent.dst_offset,
                    len: intent.len,
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });
        Ok(())
    }
    pub fn read_symlink(&self, path: impl AsRef<str>) -> Result<Vec<u8>> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let record = self.inode(inode_id)?;
        if record.kind() != NodeKind::Symlink {
            return Err(FileSystemError::NotFile {
                path: path.to_string(),
                kind: record.kind(),
            });
        }
        self.read_content(inode_id, &record)
    }

    pub fn replace_file(&mut self, path: impl AsRef<str>, bytes: &[u8]) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("replace file content")?;
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        // Flush any buffered writes before reading the record, so the
        // inode size and data_version match the content in the store.
        self.flush_write_buffer(inode_id)?;
        let record = self.inode(inode_id)?.clone();
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: path.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: path.to_string(),
                kind: record.kind(),
            });
        }
        let content_len = bytes.len() as u64;
        let blake3_hash = blake3::hash(&bytes);
        let result = self.replace_content(inode_id, record, bytes.to_vec())?;
        let birth_txg = self.filesystem.commit_group.current_commit_group().0;
        let _ = self.filesystem.extent_allocator.finalize_data_extent(
            inode_id.0,
            0,
            content_len,
            *blake3_hash.as_bytes(),
            birth_txg,
        );
        Ok(result)
    }

    // ── Write-buffer management ───────────────────────────────

    fn coalesced_write_buffer_patches<'a>(
        segments: impl ExactSizeIterator<Item = (u64, &'a [u8])>,
    ) -> Vec<CoalescedBufferedWritePatch<'a>> {
        let mut patches = Vec::with_capacity(segments.len());
        for (offset, bytes) in segments {
            debug_assert!(!bytes.is_empty());
            patches.push(CoalescedBufferedWritePatch { offset, bytes });
        }
        patches
    }

    fn coalesce_byte_ranges(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
        ranges.retain(|(start, end)| start < end);
        ranges.sort_by_key(|(start, _)| *start);

        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
        for (start, end) in ranges {
            match merged.last_mut() {
                Some((_, merged_end)) if start <= *merged_end => {
                    *merged_end = (*merged_end).max(end);
                }
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    fn coalesced_write_segment_ranges(
        &self,
        segments: &[(u64, Vec<u8>)],
    ) -> Result<Vec<(u64, u64)>> {
        let mut ranges = Vec::with_capacity(segments.len());
        for (offset, data) in segments {
            if data.is_empty() {
                continue;
            }
            let len = u64::try_from(data.len()).map_err(|_| FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
            let end = offset
                .checked_add(len)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            ranges.push((*offset, end));
        }
        Self::coalesce_byte_ranges(ranges)
            .into_iter()
            .map(|(start, end)| {
                let len = end
                    .checked_sub(start)
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })?;
                Ok((start, len))
            })
            .collect()
    }

    fn coalesced_patch_ranges(
        &self,
        patches: &[CoalescedBufferedWritePatch<'_>],
    ) -> Result<Vec<(u64, u64)>> {
        let mut ranges = Vec::with_capacity(patches.len());
        for patch in patches {
            if patch.bytes.is_empty() {
                continue;
            }
            let len =
                u64::try_from(patch.bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            let end = patch
                .offset
                .checked_add(len)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            ranges.push((patch.offset, end));
        }
        Self::coalesce_byte_ranges(ranges)
            .into_iter()
            .map(|(start, end)| {
                let len = end
                    .checked_sub(start)
                    .ok_or(FileSystemError::SizeOverflow {
                        requested: u64::MAX,
                    })?;
                Ok((start, len))
            })
            .collect()
    }

    fn finalize_write_buffer(&mut self, inode_id: InodeId, buffer: &WriteBuffer) {
        for (offset, data) in buffer.segments() {
            // Finalize PendingData extents with the real BLAKE3 content
            // checksum and current commit-group provenance.
            let data_len = data.len() as u64;
            let blake3_hash = blake3::hash(&data);
            let birth_txg = self.filesystem.commit_group.current_commit_group().0;
            let _ = self.filesystem.extent_allocator.finalize_data_extent(
                inode_id.0,
                offset,
                data_len,
                *blake3_hash.as_bytes(),
                birth_txg,
            );
            // Clear the dirty range only after the authoritative data path
            // (content layout + extent allocation) has succeeded (#5940).
            self.filesystem
                .writeback_range_tracker
                .lock()
                .expect("locked")
                .clear_range(inode_id, offset, data_len);
        }
        // Both seal paths have installed verified content and retired the
        // write buffer; no unpublished payload remains to reserve here.
        self.filesystem.buffered_space.remove(&inode_id);
    }

    fn rewrite_content_with_patch_batch(
        &mut self,
        inode_id: InodeId,
        old_record: InodeRecord,
        patches: &[CoalescedBufferedWritePatch<'_>],
        new_size: u64,
        pending_record: Option<InodeRecord>,
        mut detached: Option<PreparedNewFile>,
    ) -> Result<InodeRecord> {
        let uses_pending_version = pending_record.is_some();
        let planned_tick = pending_record.as_ref().map_or_else(
            || next_generation_after(self.filesystem.state.generation),
            |record| record.data_version,
        );
        let mut planned_record = pending_record.unwrap_or_else(|| old_record.clone());
        planned_record.size = new_size;
        if !uses_pending_version {
            planned_record.data_version = planned_tick;
            planned_record.metadata_version = planned_tick;
        }
        let content_patches: Vec<ContentOverlayPatch<'_>> = patches
            .iter()
            .map(|patch| ContentOverlayPatch {
                offset: patch.offset,
                bytes: &patch.bytes,
            })
            .collect();
        Self::ensure_file_like_content(inode_id, &old_record)?;
        let predecessor = self
            .mounted_content_reader()
            .read_patch_predecessor(inode_id, &old_record)?;
        let old_layout = predecessor.layout();
        let planned_entries = planned_chunk_allocation_entries_for_patch_batch_layout(
            old_layout,
            &planned_record,
            &content_patches,
            true,
        )?;
        #[cfg(feature = "policy-observation")]
        let old_allocation_bytes = self.authenticated_live_content_allocation_bytes(&old_record)?;
        #[cfg(feature = "policy-observation")]
        let allocation_bytes = allocation_bytes(&planned_entries)?;
        let dirty_allocation_bytes = dirty_patch_batch_allocation_bytes(old_layout.write_chunk_size(), new_size, patches)?;
        #[cfg(feature = "policy-observation")]
        let new_blocks = allocation_bytes / content_chunk_size() as u64;
        let patch_ranges = self.coalesced_patch_ranges(patches)?;
        let replaced_data_bytes =
            Self::materialized_layout_bytes_in_ranges(old_layout, old_record.size, &patch_ranges)?;
        #[cfg(feature = "policy-observation")]
        if allocation_bytes > old_allocation_bytes {
            self.ensure_obligation_capacity("staging_dirty", new_blocks, Some(inode_id))?;
        }
        self.ensure_content_capacity_with_planned_inode(Some(inode_id), planned_entries.clone())?;

        // An accepted buffered write already owns its inode version and
        // commit-group charge. Preparing immutable content must not roll
        // that group back on refusal. A direct write still owns its rollback.
        if !uses_pending_version {
            self.begin_mutation("rewrite file content")?;
            Self::advance_subtree_revision(&mut planned_record);
        }
        let mut record = planned_record;
        let prepared = (|| {
            // The previous owner may have sealed content but not published the inode.
            // Retry only an immutable preflight conflict; a read or barrier error
            // is not evidence that another version may safely be used.
            let mut content_write = loop {
                let mut dedup = self.filesystem.dedup_index.borrow_mut();
                let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
                let pool_store = self.store.pool_mut().pool_store_mut();
                let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
                let attempt = write_mounted_content_with_patch_batch(
                    WriteChunkedContentPatchBatch {
                            dedup_enabled: self.filesystem.dedup_enabled,
                            store: &mut content_store,
                            inode_id,
                            old_record: &old_record,
                            new_record: &record,
                            patches: &content_patches,
                            allow_holes: true,
                            dedup_index: &mut dedup,
                            #[cfg(feature = "quorum-write")]
                            quorum_store: self.filesystem.quorum_store.as_mut(),
                            compression_policy: &self.filesystem.content_compression_policy,
                            workers: Some(&mut self.write_chunk_workers),
                    },
                    &predecessor,
                    detached.take(),
                );
                drop(dedup);
                match attempt {
                    Err(FileSystemError::Store(StoreError::ImmutableKeyOccupied { .. }))
                        if !self.filesystem.dedup_enabled => {}
                    result => break result?,
                }
                record.data_version = self.filesystem.state.generation.max(record.data_version)
                    .checked_add(1).ok_or(FileSystemError::SizeOverflow { requested: u64::MAX })?;
                record.metadata_version = record.data_version;
                if self.filesystem.allocator_policy.content_capacity_bytes != u64::MAX {
                    let entries = planned_chunk_allocation_entries_for_patch_batch_layout(
                        old_layout, &record, &content_patches, true,
                    )?;
                    self.ensure_content_capacity_with_planned_inode(Some(inode_id), entries)?;
                }
            };
            self.filesystem.publication_chunk_evidence.record_checked_batch(&mut content_write);
            self.rewrite_side_state_after_content_write(
                inode_id,
                old_layout,
                &record,
                &content_write,
            )
        })();
        let (mut rewrite_trim_plan, receipted_allocation_entries) = match prepared {
            Ok(plan) => plan,
            Err(err) => {
                if !uses_pending_version {
                    self.rollback_mutation_delta();
                }
                return Err(err);
            }
        };
        if uses_pending_version {
            self.filesystem.mutation_recorded_commit_group_write = true;
        }
        // Install the new version only after its content has been sealed.
        self.filesystem.state.generation = self.filesystem.state.generation.max(record.data_version);
        rewrite_trim_plan.replaced_data_bytes = replaced_data_bytes;
        if dirty_allocation_bytes > 0 && !uses_pending_version {
            self.filesystem
                .dirty_set
                .record_data_write(inode_id, dirty_allocation_bytes);
            let _accepted_by_commit_group =
                self.record_mutation_commit_group_write(dirty_allocation_bytes);
        }
        #[cfg(feature = "policy-observation")]
        self.record_policy_allocation_claim(inode_id, new_blocks, record.data_version);

        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        if uses_pending_version {
            self.filesystem
                .buffered_write_base_records
                .remove(&inode_id);
        }
        if !uses_pending_version || record.data_version != planned_tick {
            self.mark_inode_metadata_dirty(inode_id);
            Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, record.clone());
            self.filesystem
                .inode_cache
                .borrow_mut()
                .invalidate(inode_id);
            self.mark_inode_content_dirty(inode_id);
        }
        self.account_rewrite_replaced_data(rewrite_trim_plan.replaced_data_bytes);
        let committed = if uses_pending_version {
            // Write acceptance already assigned this version to the current
            // commit group. Materializing its bytes during writeback is part
            // of closing that commit group, not a new mutation that may start
            // another commit recursively.
            record
        } else {
            self.commit_mutation(record)?
        };
        if let Some(entries) = receipted_allocation_entries {
            self.filesystem
                .authenticated_content_allocation_cache
                .record_live_entries(&committed, entries);
        }
        self.apply_rewrite_trim_plan(rewrite_trim_plan);
        Ok(committed)
    }

    fn can_prepare_new_file(&self) -> bool {
        #[cfg(feature = "quorum-write")]
        if self.filesystem.quorum_store.is_some() {
            return false;
        }
        !self.filesystem.dedup_enabled && !cfg!(feature = "policy-observation")
    }

    fn new_file_image_size(&self, inode: InodeId) -> Option<u64> {
        if !self.can_prepare_new_file() {
            return None;
        }
        let base = self.filesystem.buffered_write_base_records.get(&inode)?;
        let record = self.filesystem.state.inodes.get(&inode)?;
        // Work already handled by parallel workers keeps that path. This
        // slice moves at most 512 KiB of otherwise-inline preparation.
        if base.size != 0 || !matches!(record.kind(), NodeKind::File)
            || record.data_version == base.data_version
            || record.size <= u64::from(content_chunk_size()) || record.size >= 512 * 1024
        {
            return None;
        }
        self.filesystem.write_buffers.get(&inode)?.single_extent_ending_at(record.size)?;
        Some(record.size)
    }

    fn pin_new_file(&mut self, inode: InodeId) -> Option<NewFileImage> {
        let size = self.new_file_image_size(inode)?;
        let (start, bytes) = self.filesystem.write_buffers.get_mut(&inode)?.pin_single_extent(size)?;
        Some(NewFileImage {
            base_version: self.filesystem.buffered_write_base_records.get(&inode)?.data_version,
            record: self.filesystem.state.inodes.get(&inode)?.clone(),
            start,
            bytes,
            policy: self.filesystem.content_compression_policy.clone(),
        })
    }

    fn new_file_image_is_current(&self, inode: InodeId, image: &NewFileImage) -> bool {
        self.can_prepare_new_file()
            && self.filesystem.content_compression_policy == image.policy
            && self.filesystem.buffered_write_base_records.get(&inode)
                .is_some_and(|base| base.size == 0 && base.data_version == image.base_version)
            && self.filesystem.state.inodes.get(&inode).is_some_and(|record| {
                record.kind() == NodeKind::File && record.data_version == image.record.data_version
                    && record.size == image.record.size
            })
            && self.filesystem.write_buffers.get(&inode)
                .is_some_and(|buffer| buffer.still_pins(image.start, &image.bytes))
    }

    fn materialize_write_buffer(
        &mut self,
        inode_id: InodeId,
        prepared: Option<PreparedNewFile>,
    ) -> Result<bool> {
        self.ensure_mutation_allowed("flush inode write buffer")?;
        self.snapshot_write_buffers_for_rollback();
        let buffer = self.filesystem.write_buffers.remove(&inode_id);
        let result = (|| {
            let Some(base) = self
                .filesystem
                .buffered_write_base_records
                .get(&inode_id)
                .cloned()
            else {
                return if buffer.as_ref().is_some_and(|buffer| !buffer.is_empty()) {
                    Err(FileSystemError::CorruptState {
                        reason: "buffered write is missing its base inode record",
                    })
                } else {
                    Ok(false)
                };
            };
            let pending = self.filesystem.state.inodes.get(&inode_id).cloned().ok_or(
                FileSystemError::CorruptState {
                    reason: "buffered write is missing its live inode record",
                },
            )?;
            if buffer
                .as_ref()
                .and_then(WriteBuffer::max_offset)
                .is_some_and(|end| end > pending.size)
            {
                return Err(FileSystemError::CorruptState {
                    reason: "buffered write extends past the live inode size",
                });
            }
            let patches = buffer.as_ref().map_or_else(Vec::new, |buffer| {
                Self::coalesced_write_buffer_patches(buffer.segments())
            });
            self.rewrite_content_with_patch_batch(
                inode_id,
                base,
                &patches,
                pending.size,
                Some(pending),
                prepared,
            )?;
            Ok(true)
        })();
        if let Some(buffer) = buffer {
            match result {
                Ok(true) => {
                    self.finalize_write_buffer(inode_id, &buffer);
                }
                Ok(false) => {}
                Err(_) => {
                    self.filesystem.write_buffers.insert(inode_id, buffer);
                }
            }
        }
        result
    }

    // A buffered shrink leaves the old immutable base readable internally.
    // Before allowing its logical EOF to grow, materialize the clipped
    // version so the new extent can inherit only the surviving prefix.
    fn materialize_shrink_before_growth(
        &mut self,
        inode_id: InodeId,
        live_size: u64,
        new_size: u64,
    ) -> Result<()> {
        if new_size > live_size
            && self
                .filesystem
                .buffered_write_base_records
                .get(&inode_id)
                .is_some_and(|base| base.size > live_size)
        {
            self.flush_write_buffer(inode_id)?;
        }
        Ok(())
    }

    fn has_buffered_file_state(&self, inode: InodeId) -> bool {
        self.filesystem.write_buffers.contains_key(&inode)
            || self.filesystem.buffered_write_base_records.contains_key(&inode)
    }

    /// Flush buffered writes for a single inode to the object store.
    pub fn flush_write_buffer(&mut self, inode_id: InodeId) -> Result<()> {
        self.flush_write_buffer_with_prepared(inode_id, None)
    }

    fn flush_write_buffer_with_prepared(
        &mut self,
        inode_id: InodeId,
        prepared: Option<PreparedNewFile>,
    ) -> Result<()> {
        if self.materialize_write_buffer(inode_id, prepared)? {
            // Accepted buffered bytes already belong to this commit group.
            // Decide whether to publish only after their Pool content and
            // extent state are complete. `do_commit()` uses the internal
            // materialization path below, so flushing from a commit cannot
            // recursively start another commit.
            self.commit_mutation(())?;
        }
        Ok(())
    }

    /// Flush all write buffers to the object store.
    pub fn flush_all_write_buffers(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("flush all write buffers")?;
        let inodes: Vec<InodeId> = self.filesystem.write_buffers.keys().copied().collect();
        let mut next = 0;
        while let Some(&inode_id) = inodes.get(next) {
            let grouped = self.materialize_small_file_group(&inodes[next..])?;
            if grouped == 0 {
                self.materialize_write_buffer(inode_id, None)?;
                next += 1;
            } else {
                next += grouped;
            }
        }
        Ok(())
    }

    /// Seal a bounded prefix of complete, single-chunk file images together.
    /// A sparse update, inherited payload, or policy requiring individual
    /// admission uses the ordinary rewrite. No per-file close waits to fill
    /// a group; only the already-admitted work of a filesystem drain joins.
    fn materialize_small_file_group(&mut self, inodes: &[InodeId]) -> Result<usize> {
        if inodes.len() < 2
            || self.filesystem.dedup_enabled
            || self.filesystem.allocator_policy.content_capacity_bytes != u64::MAX
            || self.filesystem.content_compression_policy.algorithm
                != ContentCompressionAlgorithm::None
            || cfg!(feature = "policy-observation")
        {
            return Ok(0);
        }
        #[cfg(feature = "quorum-write")]
        if self.filesystem.quorum_store.is_some() {
            return Ok(0);
        }

        // Bound both record overhead and transient encoded bytes regardless
        // of the size of the accepted writeback frontier.
        const FILES: usize = 64;
        const BYTES: usize = 4 << 20;
        let mut credit = BYTES;
        let mut selected = 0;
        for &inode_id in inodes.iter().take(FILES) {
            let (Some(base), Some(record), Some(buffer)) = (
                self.filesystem.buffered_write_base_records.get(&inode_id),
                self.filesystem.state.inodes.get(&inode_id),
                self.filesystem.write_buffers.get(&inode_id),
            ) else {
                break;
            };
            if base.size != 0
                || !matches!(record.kind(), NodeKind::File)
                || record.data_version == base.data_version
                || record.size > u64::from(content_chunk_size())
            {
                break;
            }
            let mut segments = buffer.segments();
            let Some((0, data)) = segments.next() else {
                break;
            };
            if segments.len() != 0 || data.len() as u64 != record.size || data.len() > credit {
                break;
            }
            credit -= data.len();
            selected += 1;
        }
        if selected < 2 {
            return Ok(0);
        }

        self.ensure_mutation_allowed("seal buffered file group")?;
        let mut old_layouts = Vec::with_capacity(selected);
        let mut files = Vec::with_capacity(selected);
        for &inode_id in &inodes[..selected] {
            let base = &self.filesystem.buffered_write_base_records[&inode_id];
            let old = self.read_committed_content_layout(inode_id, base)?;
            if !matches!(&old, ContentLayout::Chunked(manifest)
                if manifest.chunks.is_empty() && manifest.chunk_size == content_chunk_size())
            {
                // Preserve the ordinary behavior for legacy or unexpected
                // empty layouts rather than synthesizing a different base.
                return Ok(0);
            }
            let record = self.filesystem.state.inodes[&inode_id].clone();
            let (_, data) = self.filesystem.write_buffers[&inode_id]
                .segments()
                .next()
                .expect("selected complete write buffer");
            files.push(PreparedSmallFile::new(
                record,
                data,
                &self.filesystem.content_compression_policy,
            )?);
            old_layouts.push(old);
        }
        let dataset_id = self.object_keyspace().dataset_id();
        let mut store =
            FilesystemContentWriteStore::new(self.store.pool_mut().pool_store_mut(), dataset_id);
        let outcomes = match store.seal_small_files(&files) {
            // The batch wrote nothing. Let the individual file recover its version.
            Err(FileSystemError::Store(StoreError::ImmutableKeyOccupied { .. })) => return Ok(0),
            result => result?,
        };

        let side_state: Vec<_> = files
            .iter()
            .zip(&old_layouts)
            .zip(&outcomes)
            .map(|((file, old), outcome)| {
                self.rewrite_side_state_after_content_write(
                    file.record.inode_id,
                    old,
                    &file.record,
                    outcome,
                )
            })
            .collect::<Result<_>>()?;

        self.snapshot_write_buffers_for_rollback();
        self.filesystem.mutation_recorded_commit_group_write = true;
        for (file, (trim, entries)) in files.into_iter().zip(side_state) {
            if file.has_chunk() {
                self.filesystem.dedup_index.borrow_mut().record_chunk_written();
            }
            let record = file.record;
            let inode_id = record.inode_id;
            self.filesystem
                .inode_cache
                .borrow_mut()
                .invalidate(inode_id);
            self.filesystem
                .buffered_write_base_records
                .remove(&inode_id);
            if let Some(entries) = entries {
                self.filesystem
                    .authenticated_content_allocation_cache
                    .record_live_entries(&record, entries);
            }
            self.apply_rewrite_trim_plan(trim);
            let buffer = self
                .filesystem
                .write_buffers
                .remove(&inode_id)
                .expect("sealed write buffer remains owned");
            self.finalize_write_buffer(inode_id, &buffer);
        }
        Ok(selected)
    }

    fn flush_file_write_buffer_for_entry(&mut self, entry: &NamespaceEntry) -> Result<()> {
        if entry.kind() == NodeKind::File {
            self.flush_write_buffer(entry.inode_id)?;
        }
        Ok(())
    }

    /// Expose write-buffer config for daemon-level tuning.
    #[cfg(test)]
    pub(crate) fn set_write_buffer_config(&mut self, config: WriteBufferConfig) -> Result<()> {
        self.ensure_mutation_allowed("set mounted write-buffer configuration")?;
        self.filesystem.write_buffer_config = config;
        Ok(())
    }

    pub fn set_write_buffer_flush_threshold_bytes(&mut self, bytes: usize) -> Result<()> {
        self.ensure_mutation_allowed("set mounted write-buffer flush threshold")?;
        self.filesystem.write_buffer_config.flush_threshold_bytes = bytes;
        Ok(())
    }

    pub fn read_from_write_buffer(
        &self,
        inode_id: InodeId,
        offset: u64,
        len: usize,
    ) -> Option<Vec<u8>> {
        self.filesystem
            .write_buffers
            .get(&inode_id)
            .and_then(|wb| wb.read_overlap(offset, len))
    }

    pub(crate) fn sparse_zero_range_copy_len(
        &self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<Option<u64>> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let record = self.inode(inode_id)?;
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: path.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: path.to_string(),
                kind: record.kind(),
            });
        }
        if length == 0 {
            return Ok(Some(0));
        }
        if offset >= record.size {
            return Ok(Some(0));
        }
        let copy_len = record.size.saturating_sub(offset).min(length);
        if copy_len == 0 {
            return Ok(Some(0));
        }
        if self
            .write_buffers
            .get(&inode_id)
            .is_some_and(|buffer| buffer.overlaps_range(offset, copy_len))
        {
            return Ok(None);
        }

        let copy_end = offset
            .checked_add(copy_len)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let committed = self.committed_record_for_buffered_read(inode_id, &record);
        if offset >= committed.size {
            return Ok(Some(copy_len));
        }
        let layout = self.read_committed_content_layout(inode_id, &committed)?;
        let ContentLayout::Chunked(manifest) = layout else {
            return Ok(None);
        };
        for chunk_ref in &manifest.chunks {
            if chunk_ref.is_hole() {
                continue;
            }
            let chunk_start = content_chunk_start(manifest.chunk_size, chunk_ref.chunk_index)?;
            let chunk_end = chunk_start
                .checked_add(u64::from(chunk_ref.len))
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?
                .min(committed.size);
            if chunk_start < copy_end && chunk_end > offset {
                return Ok(None);
            }
        }
        Ok(Some(copy_len))
    }

    fn sparse_zero_write_is_noop(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        len: usize,
    ) -> Result<bool> {
        if len == 0 {
            return Ok(false);
        }
        let write_len = u64::try_from(len).map_err(|_| FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
        let write_end = offset
            .checked_add(write_len)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        if write_end > record.size {
            return Ok(false);
        }
        if self
            .write_buffers
            .get(&inode_id)
            .is_some_and(|buffer| buffer.overlaps_range(offset, write_len))
        {
            return Ok(false);
        }
        if !self
            .extent_allocator
            .lookup_extents(inode_id.0, offset, write_len)
            .is_empty()
        {
            return Ok(false);
        }
        // The live inode advances as soon as a buffered write is accepted,
        // while its content remains readable under the saved Pool base record
        // until writeback. Inspect only the committed overlap; bytes beyond
        // that record are sparse when no buffered or allocated range covers
        // them.
        let committed = self.committed_record_for_buffered_read(inode_id, record);
        if offset >= committed.size {
            return Ok(true);
        }
        let committed_write_len = write_end.min(committed.size).saturating_sub(offset);
        let committed_write_len =
            usize::try_from(committed_write_len).map_err(|_| FileSystemError::SizeOverflow {
                requested: committed_write_len,
            })?;
        let layout = self.read_committed_content_layout(inode_id, &committed)?;
        let ContentLayout::Chunked(manifest) = layout else {
            return Ok(false);
        };
        let Some((first_chunk, last_chunk)) =
            overlay_chunk_index_bounds(manifest.chunk_size, committed.size, offset, committed_write_len)?
        else {
            return Ok(false);
        };
        for chunk_index in first_chunk..=last_chunk {
            if find_chunk_in_manifest(&manifest, chunk_index)
                .is_some_and(|chunk_ref| !chunk_ref.is_hole())
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Return the effective (logical) file size, accounting for buffered
    /// writes that have not yet been flushed to the object store.
    ///
    /// This is `max(committed_size, write_buffer_max_offset)` so callers
    /// see the size the application last wrote, even before fsync.
    pub(crate) fn effective_file_size(&self, inode_id: InodeId) -> u64 {
        let committed = self
            .state
            .inodes
            .get(&inode_id)
            .map(|r| r.size)
            .unwrap_or(0);
        if let Some(wb) = self.filesystem.write_buffers.get(&inode_id) {
            wb.max_offset().map_or(committed, |mo| committed.max(mo))
        } else {
            committed
        }
    }

    fn committed_record_for_buffered_read(
        &self,
        inode_id: InodeId,
        adjusted_record: &InodeRecord,
    ) -> InodeRecord {
        if let Some(record) = self.filesystem.buffered_write_base_records.get(&inode_id) {
            return record.clone();
        }
        if let Some(record) = self.filesystem.state.inodes.get(&inode_id) {
            return record.clone();
        }
        if let Some(cached) = self.filesystem.inode_cache.borrow_mut().get(inode_id) {
            return cached.inode.clone();
        }
        adjusted_record.clone()
    }

    fn committed_inode_record(&self, inode_id: InodeId) -> Result<InodeRecord> {
        if let Some(record) = self.filesystem.buffered_write_base_records.get(&inode_id) {
            return Ok(record.clone());
        }
        if let Some(record) = self.filesystem.state.inodes.get(&inode_id) {
            return Ok(record.clone());
        }
        if let Some(cached) = self.filesystem.inode_cache.borrow_mut().get(inode_id) {
            return Ok(cached.inode.clone());
        }
        if !self.filesystem.state.known_inode_ids.contains(&inode_id) && inode_id != ROOT_INODE_ID {
            return Err(FileSystemError::CorruptState {
                reason: "inode id is missing from the inode table",
            });
        }
        let fallback = self.mounted_metadata_fallback_authority();
        debug_assert_eq!(
            fallback.transform_mode(),
            MountedMetadataFallbackTransformMode::RawMetadataOnlyNoDeviceTransforms,
        );
        let bytes = fallback
            .read_inode_bytes(inode_id)?
            .ok_or(FileSystemError::CorruptState {
                reason: "known inode id references a missing inode object in store",
            })?;
        let record = decode_inode(&bytes)?;
        if record.inode_id != inode_id {
            return Err(FileSystemError::CorruptState {
                reason: "inode object id does not match requested id",
            });
        }
        Ok(record)
    }

    fn write_buffer_uncovered_ranges(
        &self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Vec<(u64, u64)> {
        self.filesystem
            .write_buffers
            .get(&inode_id)
            .map(|wb| wb.unbuffered_ranges(offset, length))
            .unwrap_or_else(|| {
                if length == 0 {
                    Vec::new()
                } else {
                    vec![(offset, length)]
                }
            })
    }

    fn range_bytes(ranges: &[(u64, u64)]) -> Result<u64> {
        ranges.iter().try_fold(0_u64, |sum, (_, length)| {
            sum.checked_add(*length)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })
        })
    }

    fn account_new_file_content(
        &mut self,
        _inode_id: InodeId,
        content_bytes: u64,
        _allocation_bytes: u64,
        _tick: u64,
    ) -> Result<()> {
        if content_bytes > 0 {
            let handle = self.reserve_with_hierarchy(content_bytes)?;
            handle.commit();
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(SpaceDelta::new_write(content_bytes));
            self.filesystem
                .state
                .space_accounting
                .track_physical_write(content_bytes);
        }

        #[cfg(feature = "policy-observation")]
        {
            let new_blocks = _allocation_bytes / content_chunk_size() as u64;
            self.record_policy_allocation_claim(_inode_id, new_blocks, _tick);
        }

        Ok(())
    }

    #[cfg(feature = "policy-observation")]
    fn record_policy_allocation_claim(&mut self, inode_id: InodeId, blocks: u64, generation: u64) {
        self.filesystem
            .obligation_ledger
            .release_claims_for_inode(inode_id);
        if blocks > 0 {
            self.filesystem
                .obligation_ledger
                .claim(ClaimEntry {
                    claim_id: ClaimId::new(),
                    budget_domain: BudgetDomainId::from_str("staging_dirty"),
                    blocks,
                    inode_id,
                    reason: ClaimReason::Write,
                    authorized_by: StorageAuthorityToken::ABSENT,
                    generation,
                })
                .ok();
        }
        let _ = self.filesystem.budget_domain.admit_claim(ClaimEntryRecord {
            claim_id: ClaimId::new(),
            claimant_ref: ClaimantRef::Service {
                service_name: "staging_dirty".into(),
            },
            claim_class: ClaimClass::Product,
            claimed_bytes: blocks * content_chunk_size() as u64,
            committed_bytes: 0,
            inode_id: Some(inode_id),
            freshness_fence_ref: None,
            claim_receipt_ref: StorageAuthorityToken::ABSENT,
            expiration_deadline: None,
        });
    }

    fn record_dirty_buffer_discard(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.filesystem
            .state
            .space_accounting
            .track_physical_free(bytes);
        self.filesystem.dataset_capacity.record_free(bytes);
    }

    fn ensure_content_write_not_over_capacity(&self, requested: u64) -> Result<()> {
        let allocated = self.filesystem.dataset_capacity.used_bytes();
        let capacity = self.filesystem.dataset_capacity.total_bytes();
        if requested > 0 && allocated > capacity {
            return Err(FileSystemError::NoSpace {
                resource: LocalStorageResource::ContentBytes,
                requested,
                available: self.filesystem.dataset_capacity.available_bytes(),
                capacity,
                allocated,
            });
        }
        Ok(())
    }

    fn truncate_write_buffer_for_inode(&mut self, inode_id: InodeId, size: u64) -> u64 {
        self.snapshot_write_buffers_for_rollback();
        let mut freed = 0_u64;
        let remove = match self.filesystem.write_buffers.get_mut(&inode_id) {
            Some(wb) => {
                freed = wb.truncate(size) as u64;
                wb.is_empty()
            }
            None => false,
        };
        if remove {
            self.filesystem.write_buffers.remove(&inode_id);
            self.filesystem
                .buffered_write_base_records
                .remove(&inode_id);
        }
        self.reconcile_buffered_claim(inode_id);
        freed
    }

    /// Trim a still-open buffered content epoch without discarding its base
    /// record when the final truncate removes every buffered byte.
    ///
    /// The matching inode version remains pending until writeback, fsync,
    /// close, or commit-group pressure materializes the final layout.
    fn truncate_pending_write_buffer_for_inode(&mut self, inode_id: InodeId, size: u64) -> u64 {
        self.snapshot_write_buffers_for_rollback();
        let freed = self
            .filesystem
            .write_buffers
            .get_mut(&inode_id)
            .map_or(0, |b| b.truncate(size) as u64);
        freed
    }

    fn clear_write_buffer_ranges(&mut self, inode_id: InodeId, ranges: &[(u64, u64)]) -> u64 {
        if ranges.is_empty() || !self.filesystem.write_buffers.contains_key(&inode_id) {
            return 0;
        }
        self.snapshot_write_buffers_for_rollback();
        let mut cleared = 0_u64;
        let remove = match self.filesystem.write_buffers.get_mut(&inode_id) {
            Some(wb) => {
                for (offset, length) in ranges {
                    cleared = cleared.saturating_add(wb.clear_range(*offset, *length) as u64);
                }
                wb.is_empty()
            }
            None => false,
        };
        if remove {
            self.filesystem.write_buffers.remove(&inode_id);
            self.filesystem
                .buffered_write_base_records
                .remove(&inode_id);
        }
        self.reconcile_buffered_claim(inode_id);
        cleared
    }

    fn discard_dirty_write_buffer_ranges(&mut self, inode_id: InodeId, ranges: &[(u64, u64)]) {
        let cleared = self.clear_write_buffer_ranges(inode_id, ranges);
        self.record_dirty_buffer_discard(cleared);
    }

    fn discard_dirty_write_buffer_range(&mut self, inode_id: InodeId, offset: u64, length: u64) {
        self.discard_dirty_write_buffer_ranges(inode_id, &[(offset, length)]);
    }

    fn truncate_dirty_write_buffer_for_inode(&mut self, inode_id: InodeId, size: u64) {
        let freed = self.truncate_write_buffer_for_inode(inode_id, size);
        self.record_dirty_buffer_discard(freed);
    }

    fn clear_writeback_ranges_from(&self, inode_id: InodeId, offset: u64) {
        let length = u64::MAX.saturating_sub(offset);
        if length == 0 {
            return;
        }
        self.filesystem
            .writeback_range_tracker
            .lock()
            .expect("locked")
            .clear_range(inode_id, offset, length);
    }

    fn read_with_write_buffer_overlay(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        len: usize,
    ) -> Result<Option<Vec<u8>>> {
        let Some(wb) = self.filesystem.write_buffers.get(&inode_id) else {
            return Ok(None);
        };

        let effective_size = wb.max_offset().unwrap_or(0).max(record.size);
        if len == 0 || offset >= effective_size {
            return Ok(Some(Vec::new()));
        }
        let requested = u64::try_from(len).map_err(|_| FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
        let available = effective_size.saturating_sub(offset).min(requested);
        let read_len = usize::try_from(available).map_err(|_| FileSystemError::SizeOverflow {
            requested: available,
        })?;
        if wb.contains_range(offset, available) {
            return wb.read_overlap(offset, read_len).map(Some).ok_or(
                FileSystemError::CorruptState {
                    reason: "write buffer covered range without readable buffered bytes",
                },
            );
        }
        let mut bytes = vec![0u8; read_len];

        let base_record = self.committed_record_for_buffered_read(inode_id, record);
        if offset < base_record.size {
            let base_len_u64 = base_record.size.saturating_sub(offset).min(available);
            let base_len =
                usize::try_from(base_len_u64).map_err(|_| FileSystemError::SizeOverflow {
                    requested: base_len_u64,
                })?;
            if base_len > 0 {
                let base =
                    self.read_committed_content_range(inode_id, &base_record, offset, base_len)?;
                if base.len() > base_len {
                    return Err(FileSystemError::CorruptState {
                        reason: "object-store read exceeded requested overlay base range",
                    });
                }
                bytes[..base.len()].copy_from_slice(&base);
            }
        }

        let overlay_hit = wb.overlay_range(offset, &mut bytes);
        // A buffered write advances the live inode's content identity before
        // writeback materializes that version.  When the requested range does
        // not intersect buffered bytes, the data copied above still came from
        // the saved Pool-readable base and must not be discarded in favour of
        // a second read through the pending live version.
        if !overlay_hit
            && effective_size == base_record.size
            && record.data_version == base_record.data_version
        {
            return Ok(None);
        }
        Ok(Some(bytes))
    }

    /// Return the admission operation increment for one buffered write.
    ///
    /// A write that overlaps or is contiguous with an existing buffered range
    /// extends that range without adding another dirty operation. A write with
    /// no permit yet always establishes at least one range charge.
    fn buffered_write_dirty_op_delta(&self, inode_id: InodeId, offset: u64, end: u64) -> u32 {
        if !self.filesystem.pending_permits.contains_key(&inode_id) {
            return 1;
        }
        let joins_existing_range =
            self.filesystem
                .write_buffers
                .get(&inode_id)
                .is_some_and(|write_buffer| {
                    write_buffer
                        .dirty_ranges()
                        .into_iter()
                        .any(|(range_start, range_end)| range_start <= end && range_end >= offset)
                });
        u32::from(!joins_existing_range)
    }

    /// Try to admit a dirty write operation through filesystem-owned limits.
    ///
    /// Acquires a `LocalAdmissionPermit` that conserves dirty-byte and dirty-op
    /// budget. The first dirty range for an inode allocates the permit;
    /// subsequent ranges expand its charge until a successful commit.
    fn try_admit_write(
        &mut self,
        inode_id: InodeId,
        dirty_bytes: u64,
        dirty_ops: u32,
    ) -> Result<()> {
        let Some(permit) = self.filesystem.pending_permits.remove(&inode_id) else {
            let permit = self
                .filesystem
                .write_admission
                .try_admit_dirty_write(dirty_bytes, dirty_ops)?;
            let replaced = self.filesystem.pending_permits.insert(inode_id, permit);
            debug_assert!(replaced.is_none());
            return Ok(());
        };

        match self
            .filesystem
            .write_admission
            .try_expand_dirty_write(permit, dirty_bytes, dirty_ops)
        {
            Ok(permit) => {
                let replaced = self.filesystem.pending_permits.insert(inode_id, permit);
                debug_assert!(replaced.is_none());
                Ok(())
            }
            Err(error) => {
                let reason = error.to_string();
                if let Some(permit) = error.into_permit() {
                    let replaced = self.filesystem.pending_permits.insert(inode_id, permit);
                    debug_assert!(replaced.is_none());
                } else {
                    self.filesystem.mutation_requires_reopen = true;
                }
                Err(FileSystemError::DirtyAdmissionRejected { reason })
            }
        }
    }

    /// Close an existing deferred group before its next write would exceed
    /// filesystem-owned dirty-work admission.
    ///
    /// The caller must re-plan against the newly committed state when this
    /// returns `true`. Explicit transactions are never split, and a request
    /// that cannot be admitted into an otherwise empty group retains the
    /// normal rejection result.
    fn commit_deferred_group_for_write_admission(
        &mut self,
        inode_id: InodeId,
        dirty_bytes: u64,
        dirty_ops: u32,
    ) -> Result<bool> {
        let admission = &mut self.filesystem.write_admission;
        let check = if self.filesystem.pending_permits.contains_key(&inode_id) {
            admission.check_dirty_write_expansion(dirty_bytes, dirty_ops)
        } else {
            admission.check_dirty_write(dirty_bytes, dirty_ops)
        };
        match check {
            Ok(()) => Ok(false),
            Err(_)
                if !self.filesystem.in_transaction
                    && !self.filesystem.pending_permits.is_empty() =>
            {
                // This commit contains only previously accepted work. The
                // incoming write has not earned a permit or touched live
                // state. A clean refusal must not undo those acknowledgements.
                self.commit_with_cleanup()?;
                Ok(true)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Release all outstanding admission permits after a successful SYNC.
    fn release_pending_permits(&mut self) -> Result<()> {
        while let Some((inode_id, permit)) = self.filesystem.pending_permits.pop_first() {
            if let Err(error) = self.filesystem.write_admission.release(permit) {
                let reason = error.to_string();
                if let Some(permit) = error.into_permit() {
                    self.filesystem.pending_permits.insert(inode_id, permit);
                }
                return Err(FileSystemError::DirtyAdmissionRejected { reason });
            }
        }
        Ok(())
    }

    /// Take a bounded peak-usage snapshot for runtime evidence collection.
    ///
    /// Resets peak counters after the snapshot so callers can poll
    /// bounded queue-depth evidence without unbounded memory growth.
    pub(crate) fn take_admission_snapshot(
        &mut self,
    ) -> Result<crate::admission::AdmissionPeakSnapshot> {
        self.ensure_mutation_allowed("reset mounted admission peak counters")?;
        Ok(self.filesystem.write_admission.take_peak_snapshot())
    }

    /// Return the current write-admission hard and effective caps.
    pub fn admission_config(&self) -> crate::admission::LocalAdmissionConfig {
        self.filesystem.write_admission.config()
    }

    pub fn write_file(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        bytes: &[u8],
    ) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let inode_ancestors = self.quota_ancestor_chain_for_parts(&parts);
        self.write_file_by_inode_with_ancestors(inode_id, &inode_ancestors, path, offset, bytes)
    }

    pub(crate) fn write_file_by_inode(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        bytes: &[u8],
    ) -> Result<InodeRecord> {
        let inode_ancestors = self.quota_ancestors_for_inode(inode_id);
        self.write_file_by_inode_with_ancestors(
            inode_id,
            &inode_ancestors,
            &format!("inode:{}", inode_id.get()),
            offset,
            bytes,
        )
    }

    fn write_file_by_inode_with_ancestors(
        &mut self,
        inode_id: InodeId,
        inode_ancestors: &[InodeId],
        target: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("write mounted file by inode")?;
        let initial_record = self.inode(inode_id)?.clone();
        if initial_record.kind() != NodeKind::File {
            if initial_record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: initial_record.kind(),
            });
        }

        let _start = usize::try_from(offset)
            .map_err(|_| FileSystemError::SizeOverflow { requested: offset })?;
        let bytes_len = u64::try_from(bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
        if bytes_len == 0 {
            return Ok(initial_record);
        }
        let end = offset
            .checked_add(bytes_len)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let _end_len =
            usize::try_from(end).map_err(|_| FileSystemError::SizeOverflow { requested: end })?;
        self.materialize_shrink_before_growth(inode_id, initial_record.size, end)?;
        let (
            record,
            new_size,
            delta_bytes,
            physical_admit_bytes,
            committed_record,
            replacement_credit_bytes,
            write_space_delta,
            dirty_ops,
        ) = loop {
            let record = self.inode(inode_id)?.clone();
            let new_size = record.size.max(end);
            if bytes.iter().all(|byte| *byte == 0)
                && self.sparse_zero_write_is_noop(inode_id, &record, offset, bytes.len())?
            {
                return Ok(record);
            }

            // Capacity reservation follows unique dirty-buffer growth.
            // Rewrites of bytes already buffered for this inode replace
            // in-memory data, not another future physical allocation.
            let dirty_charge_ranges =
                self.write_buffer_uncovered_ranges(inode_id, offset, bytes_len);
            let physical_admit_bytes = Self::range_bytes(&dirty_charge_ranges)?;
            let dirty_ops = self.buffered_write_dirty_op_delta(inode_id, offset, end);
            if self.commit_deferred_group_for_write_admission(
                inode_id,
                physical_admit_bytes,
                dirty_ops,
            )? {
                continue;
            }

            // A foreground admission commit can materialize every write
            // buffer and publish a new root. All capacity, quota, replacement,
            // and accounting planning below therefore runs only after the
            // commit decision and is repeated if admission ages out while
            // Pool-backed planning is in progress.
            self.ensure_content_write_not_over_capacity(bytes_len)?;
            let old_grains = crate::quota::allocation_grains_for_len(record.size);
            let new_grains = crate::quota::allocation_grains_for_len(new_size);
            let delta_bytes = new_grains.saturating_sub(old_grains);
            if delta_bytes > 0 {
                let pool_free = self.pool_free_bytes_for_quota();
                let decision = self.filesystem.state.quota_table.check_delta(
                    inode_ancestors,
                    delta_bytes,
                    0,
                    pool_free,
                );
                if decision.is_refusal() {
                    return Err(FileSystemError::from(decision));
                }
            }
            let committed_record = self.committed_inode_record(inode_id)?;
            let replacement_credit_bytes = self.capacity_replacement_credit_bytes_in_ranges(
                inode_id,
                &committed_record,
                &dirty_charge_ranges,
            )?;
            let write_space_delta =
                self.data_write_space_delta(inode_id, &[(offset, bytes_len)])?;
            if self.commit_deferred_group_for_write_admission(
                inode_id,
                physical_admit_bytes,
                dirty_ops,
            )? {
                continue;
            }
            break (
                record,
                new_size,
                delta_bytes,
                physical_admit_bytes,
                committed_record,
                replacement_credit_bytes,
                write_space_delta,
                dirty_ops,
            );
        };
        let capacity_admit_bytes = physical_admit_bytes.saturating_sub(replacement_credit_bytes);
        // A buffered write is one mounted mutation even when it reaches the
        // foreground writeback threshold immediately.  Start rollback
        // authority before accepting its capacity hold so a threshold flush
        // can publish the inode, Pool content, and accounting delta in the
        // same commit boundary.
        let mutation_was_active = self.filesystem.mutation_delta.is_some();
        let mutation_had_commit_group_write = self.filesystem.mutation_recorded_commit_group_write;
        self.begin_mutation("write mounted file data")?;
        if physical_admit_bytes > 0 {
            let reservation_error = {
                match self
                    .reserve_dataset_replacement(physical_admit_bytes, replacement_credit_bytes)
                {
                    Ok(handle) => {
                        // Immediately commit: reserved bytes become transient
                        // used bytes until the dirty buffer either flushes or
                        // is discarded.  Consuming the handle inside this
                        // scope releases its immutable borrow before rollback
                        // can mutate the transaction delta.
                        handle.commit();
                        None
                    }
                    Err(error) => Some(error),
                }
            };
            if let Some(error) = reservation_error {
                // Admission refused this operation before it changed mounted
                // state. Preserve any earlier accepted mutations in the open
                // commit group instead of rolling the whole group back.
                if mutation_was_active {
                    self.filesystem.mutation_recorded_commit_group_write =
                        mutation_had_commit_group_write;
                } else {
                    self.discard_mutation_delta();
                }
                return Err(error);
            }
        }
        check_crash_hook(CrashInjectionPoint::OpWriteBeforeExtentUpdate);
        // Buffered writes change the read overlay immediately, but the
        // committed layout remains valid until a later flush publishes it.
        // Buffer the write — flush on threshold or explicit fsync.
        let may_flush_after_ingest = self
            .write_buffers
            .get(&inode_id)
            .map(|wb| {
                wb.buffered_bytes()
                    .saturating_add(physical_admit_bytes as usize)
            })
            .unwrap_or(physical_admit_bytes as usize)
            >= self.filesystem.write_buffer_config.flush_threshold_bytes;
        let foreground_flush_rollback = if may_flush_after_ingest {
            let old_write_buffer = self.filesystem.write_buffers.get(&inode_id).cloned();
            let old_base_record = self
                .filesystem
                .buffered_write_base_records
                .get(&inode_id)
                .cloned();
            let old_live_record = self.filesystem.state.inodes.get(&inode_id).cloned();
            let old_extent_allocator = self.filesystem.extent_allocator.clone();
            let old_dirty_extent_maps = self.filesystem.state.dirty_extent_maps.clone();
            let old_dirty_ranges = self
                .writeback_range_tracker
                .lock()
                .expect("locked")
                .snapshot_ranges();
            Some((
                old_write_buffer,
                old_base_record,
                old_live_record,
                old_extent_allocator,
                old_dirty_extent_maps,
                old_dirty_ranges,
                self.filesystem.state.generation,
                self.filesystem.state.dirty_content.clone(),
                self.filesystem.state.dirty_inodes.clone(),
                self.filesystem.state.dirty_dirs.clone(),
                self.filesystem.dirty_set.clone(),
            ))
        } else {
            None
        };
        self.snapshot_write_buffers_for_rollback();
        let previous_claim = self
            .buffered_space
            .get(&inode_id)
            .map(|c| (c.claim.reserved_bytes(), c.grain));
        let admitted = self.reserve_buffered_write(inode_id, offset, end, new_size, &committed_record);
        // Acquire a write-admission permit before dirty bytes enter
        // any tracked buffer.  The permit conserves dirty-byte and
        // dirty-op budget until the commit group SYNC releases it.
        if let Err(err) =
            admitted.and_then(|_| self.try_admit_write(inode_id, physical_admit_bytes, dirty_ops))
        {
            self.restore_buffered_claim(inode_id, previous_claim);
            if mutation_was_active {
                self.filesystem
                    .dataset_capacity
                    .record_free(capacity_admit_bytes);
                self.filesystem.mutation_recorded_commit_group_write =
                    mutation_had_commit_group_write;
            } else {
                self.rollback_mutation_delta();
            }
            return Err(err);
        }
        if bytes_len > 0 {
            self.filesystem
                .writeback_range_tracker
                .lock()
                .expect("locked")
                .mark_dirty(inode_id, offset, bytes_len);
        }
        let should_flush = {
            let write_buffer_config = self.filesystem.write_buffer_config.clone();
            let wb = self
                .filesystem
                .write_buffers
                .entry(inode_id)
                .or_insert_with(|| WriteBuffer::new(write_buffer_config));
            let newly_buffered = wb.ingest(bytes, offset);
            debug_assert_eq!(newly_buffered as u64, physical_admit_bytes);
            wb.should_flush()
        };
        self.filesystem
            .buffered_write_base_records
            .entry(inode_id)
            .or_insert(committed_record);
        let tick = self.bump_generation();
        let mut pending_record = record.clone();
        pending_record.size = new_size;
        pending_record.data_version = tick;
        pending_record.metadata_version = tick;
        Self::advance_subtree_revision(&mut pending_record);
        let write_time = crate::types::current_posix_time_ns()
            .max(pending_record.posix_time.mtime_ns.saturating_add(1))
            .max(pending_record.posix_time.ctime_ns.saturating_add(1));
        pending_record.posix_time.mtime_ns = write_time;
        pending_record.posix_time.ctime_ns = write_time;
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, pending_record);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.mark_inode_content_dirty(inode_id);
        self.filesystem
            .dirty_set
            .record_data_write(inode_id, physical_admit_bytes);
        let _accepted_by_commit_group =
            self.record_mutation_commit_group_write(physical_admit_bytes);
        // PendingData must exist before a threshold-triggered foreground
        // writeback can finalize this accepted range. Allocating it after the
        // flush would replace the finalized extent with a new pending extent.
        let _ = self
            .extent_allocator
            .allocate_extent(inode_id.0, offset, bytes_len, None);
        self.filesystem.state.dirty_extent_maps.insert(inode_id);

        // These deltas describe the accepted write whose pending inode and
        // content are already dirty above.  Record them before a possible
        // threshold flush: rewrite_content may synchronously publish the
        // transaction, and that root must never precede its capacity truth.
        if delta_bytes > 0 {
            self.filesystem
                .state
                .quota_table
                .apply_delta(inode_ancestors, delta_bytes, 0);
        }
        if !write_space_delta.is_zero() {
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(write_space_delta);
        }
        self.filesystem
            .state
            .space_accounting
            .track_physical_write(physical_admit_bytes);
        if should_flush {
            if let Err(err) = self.flush_write_buffer(inode_id) {
                if !err.keeps_live_state_on_error() {
                    self.rollback_mutation_delta();
                    if let Some((
                        old_write_buffer,
                        old_base_record,
                        old_live_record,
                        old_extent_allocator,
                        old_dirty_extent_maps,
                        old_dirty_ranges,
                        old_generation,
                        old_dirty_content,
                        old_dirty_inodes,
                        old_dirty_dirs,
                        old_dirty_set,
                    )) = foreground_flush_rollback
                    {
                        match old_write_buffer {
                            Some(wb) => {
                                self.filesystem.write_buffers.insert(inode_id, wb);
                            }
                            None => {
                                self.filesystem.write_buffers.remove(&inode_id);
                            }
                        }
                        match old_base_record {
                            Some(record) => {
                                self.filesystem
                                    .buffered_write_base_records
                                    .insert(inode_id, record);
                            }
                            None => {
                                self.filesystem
                                    .buffered_write_base_records
                                    .remove(&inode_id);
                            }
                        }
                        match old_live_record {
                            Some(record) => {
                                Arc::make_mut(&mut self.filesystem.state.inodes)
                                    .insert(inode_id, record);
                            }
                            None => {
                                Arc::make_mut(&mut self.filesystem.state.inodes).remove(&inode_id);
                            }
                        }
                        self.filesystem.extent_allocator = old_extent_allocator;
                        self.filesystem.state.dirty_extent_maps = old_dirty_extent_maps;
                        self.filesystem.state.generation = old_generation;
                        self.filesystem.state.dirty_content = old_dirty_content;
                        self.filesystem.state.dirty_inodes = old_dirty_inodes;
                        self.filesystem.state.dirty_dirs = old_dirty_dirs;
                        self.filesystem.dirty_set = old_dirty_set;
                        self.filesystem
                            .inode_cache
                            .borrow_mut()
                            .invalidate(inode_id);
                        self.filesystem
                            .writeback_range_tracker
                            .lock()
                            .expect("locked")
                            .restore_ranges(old_dirty_ranges);
                        self.restore_buffered_claim(inode_id, previous_claim);
                    }
                }
                return Err(err);
            }
        }

        let result = self.inode(inode_id)?.clone();
        // Net logical capacity was committed inline before the write. On
        // error paths the caller must roll back that exact charge via
        // record_free.
        Ok(result)
    }

    pub(crate) fn write_file_ranges_direct(
        &mut self,
        path: impl AsRef<str>,
        mut segments: Vec<(u64, Vec<u8>)>,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("write mounted file ranges directly")?;
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let adjusted_record = self.inode(inode_id)?.clone();
        if adjusted_record.kind() != NodeKind::File {
            if adjusted_record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: path.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: path.to_string(),
                kind: adjusted_record.kind(),
            });
        }

        segments.retain(|(_, bytes)| !bytes.is_empty());
        if segments.is_empty() {
            return Ok(adjusted_record);
        }

        let effective_size = adjusted_record.size;
        let mut new_size = effective_size;
        for (offset, bytes) in &segments {
            let bytes_len =
                u64::try_from(bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            let end = offset
                .checked_add(bytes_len)
                .ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            let _end_len = usize::try_from(end)
                .map_err(|_| FileSystemError::SizeOverflow { requested: end })?;
            new_size = new_size.max(end);
        }
        self.materialize_shrink_before_growth(inode_id, effective_size, new_size)?;
        let written_ranges = self.coalesced_write_segment_ranges(&segments)?;
        let patches = Self::coalesced_write_buffer_patches(
            segments
                .iter()
                .map(|(offset, bytes)| (*offset, bytes.as_slice())),
        );
        let materialization_charge_ranges: Vec<(u64, u64)> = written_ranges
            .iter()
            .flat_map(|(offset, length)| {
                self.write_buffer_uncovered_ranges(inode_id, *offset, *length)
            })
            .collect();
        let physical_admit_bytes = Self::range_bytes(&materialization_charge_ranges)?;
        self.ensure_content_write_not_over_capacity(physical_admit_bytes)?;
        let old_grains = crate::quota::allocation_grains_for_len(effective_size);
        let new_grains = crate::quota::allocation_grains_for_len(new_size);
        let delta_bytes = new_grains.saturating_sub(old_grains);
        if delta_bytes > 0 {
            let inode_ancestors = self.quota_ancestor_chain_for_parts(&parts);
            let pool_free = self.pool_free_bytes_for_quota();
            let decision = self.filesystem.state.quota_table.check_delta(
                &inode_ancestors,
                delta_bytes,
                0,
                pool_free,
            );
            if decision.is_refusal() {
                return Err(FileSystemError::from(decision));
            }
        }

        let base_record = self.committed_inode_record(inode_id)?;
        let replacement_credit_bytes = self.capacity_replacement_credit_bytes_in_ranges(
            inode_id,
            &base_record,
            &materialization_charge_ranges,
        )?;
        let capacity_admit_bytes = physical_admit_bytes.saturating_sub(replacement_credit_bytes);
        let write_space_delta = self.data_write_space_delta(inode_id, &written_ranges)?;
        if physical_admit_bytes > 0 {
            // Unlike buffered writes below their materialization threshold,
            // a direct copy needs the append space immediately.
            self.store
                .ensure_physical_capacity(physical_admit_bytes)
                .map_err(|error| self.map_physical_capacity_error(error, physical_admit_bytes))?;
            let handle =
                self.reserve_dataset_replacement(physical_admit_bytes, replacement_credit_bytes)?;
            handle.commit();
        }

        check_crash_hook(CrashInjectionPoint::OpWriteBeforeExtentUpdate);

        let was_auto_commit = self.filesystem.auto_commit;
        let was_in_transaction = self.filesystem.in_transaction;
        let was_max_uncommitted_mutations = self.filesystem.max_uncommitted_mutations;
        // copy_file_range fallback writes should not force do_commit(), which
        // flushes every inode's write buffer and defeats the direct path.
        self.filesystem.auto_commit = false;
        self.filesystem.in_transaction = true;
        self.filesystem.max_uncommitted_mutations = u64::MAX;
        let result =
            self.rewrite_content_with_patch_batch(inode_id, base_record, &patches, new_size, None, None);
        self.filesystem.max_uncommitted_mutations = was_max_uncommitted_mutations;
        self.filesystem.in_transaction = was_in_transaction;
        self.filesystem.auto_commit = was_auto_commit;
        let result = match result {
            Ok(result) => result,
            Err(err) => {
                // The direct path committed only the previously unbuffered
                // part of this write. Its mutation rollback restores the
                // post-reservation snapshot, so return that charge here while
                // retaining any pre-existing dirty-buffer charge.
                self.filesystem
                    .dataset_capacity
                    .record_free(capacity_admit_bytes);
                return Err(err);
            }
        };

        if delta_bytes > 0 {
            let inode_ancestors = self.quota_ancestor_chain_for_parts(&parts);
            self.filesystem
                .state
                .quota_table
                .apply_delta(&inode_ancestors, delta_bytes, 0);
        }
        if !write_space_delta.is_zero() {
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(write_space_delta);
        }
        self.filesystem
            .state
            .space_accounting
            .track_physical_write(physical_admit_bytes);
        for (offset, bytes) in &segments {
            let bytes_len =
                u64::try_from(bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            let _ = self
                .extent_allocator
                .allocate_extent(inode_id.0, *offset, bytes_len, None);
            let blake3_hash = blake3::hash(bytes);
            let birth_txg = self.filesystem.commit_group.current_commit_group().0;
            let _ = self.filesystem.extent_allocator.finalize_data_extent(
                inode_id.0,
                *offset,
                bytes_len,
                *blake3_hash.as_bytes(),
                birth_txg,
            );
        }
        self.filesystem.state.dirty_extent_maps.insert(inode_id);
        // Clearing a materialized range transfers ownership from the dirty
        // buffer to Pool content. Its capacity charge remains live until the
        // commit boundary folds pending bytes into committed accounting.
        self.clear_write_buffer_ranges(inode_id, &written_ranges);
        if !written_ranges.is_empty() {
            let mut tracker = self
                .filesystem
                .writeback_range_tracker
                .lock()
                .expect("locked");
            for (offset, length) in &written_ranges {
                tracker.clear_range(inode_id, *offset, *length);
            }
        }
        if self.filesystem.write_buffers.contains_key(&inode_id) {
            self.filesystem
                .buffered_write_base_records
                .insert(inode_id, result.clone());
        }
        Ok(self.adjust_for_write_buffer(inode_id, result))
    }

    /// Snapshot the group before charging new hole bytes. A refusal has
    /// changed no extents, so it must not roll back earlier operations.
    fn begin_range_mutation(
        &mut self,
        operation: &'static str,
        hole_bytes: u64,
        new_unwritten: u64,
    ) -> Result<()> {
        if new_unwritten != 0 {
            let id = self.object_keyspace().dataset_id();
            let live = self.filesystem.state.space_accounting
                .projected_counters_after_pending().reserved_bytes;
            let siblings = self.parked_filesystems.iter().filter_map(|(id, engine)| {
                let space = &engine.state.space_accounting;
                space.has_pending_delta().then(|| {
                    (
                        DatasetId::from_bytes(*id),
                        space.projected_counters_after_pending().reserved_bytes,
                    )
                })
            });
            self.store
                .check_unwritten_growth(id, live, new_unwritten, siblings)
                .map_err(|error| self.map_physical_capacity_error(error, new_unwritten))?;
        }
        let opened_group = self.filesystem.mutation_delta.is_none();
        let was_recorded = self.filesystem.mutation_recorded_commit_group_write;
        self.begin_mutation(operation)?;
        if hole_bytes == 0 {
            return Ok(());
        }
        let reservation = self.reserve_dataset_growth(hole_bytes).map(|h| h.commit());
        if reservation.is_err() {
            if opened_group {
                self.discard_mutation_delta();
            }
            self.filesystem.mutation_recorded_commit_group_write = was_recorded;
        }
        reservation
    }

    pub fn fallocate_file(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let inode_ancestors = self.quota_ancestor_chain_for_parts(&parts);
        self.fallocate_file_by_inode_with_ancestors(
            inode_id,
            &inode_ancestors,
            path,
            offset,
            length,
        )
    }

    pub(crate) fn fallocate_file_by_inode(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let inode_ancestors = self.quota_ancestors_for_inode(inode_id);
        self.fallocate_file_by_inode_with_ancestors(
            inode_id,
            &inode_ancestors,
            &format!("inode:{}", inode_id.get()),
            offset,
            length,
        )
    }

    fn fallocate_file_by_inode_with_ancestors(
        &mut self,
        inode_id: InodeId,
        inode_ancestors: &[InodeId],
        target: &str,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("allocate file range by inode")?;
        let record = self.inode(inode_id)?.clone();
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        if length == 0 {
            return Ok(record);
        }
        self.flush_write_buffer(inode_id)?;
        let record = self.committed_inode_record(inode_id)?;
        let end = offset
            .checked_add(length)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let _end_len =
            usize::try_from(end).map_err(|_| FileSystemError::SizeOverflow { requested: end })?;
        let logical_size = self.effective_file_size(inode_id);
        let reservation_ranges = self.unaccounted_extent_ranges(inode_id, offset, length);
        let reserve_bytes = reservation_ranges.iter().try_fold(0_u64, |sum, (_, len)| {
            sum.checked_add(*len).ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })
        })?;
        if end <= logical_size && reserve_bytes == 0 {
            return Ok(record);
        }

        // Quota/admission covers only hole bytes that become new UNWRITTEN
        // reservations. Bytes already represented by DATA/UNWRITTEN extents
        // have already consumed quota and capacity.
        if reserve_bytes > 0 {
            let pool_free = self.pool_free_bytes_for_quota();
            let decision = self.filesystem.state.quota_table.check_delta(
                inode_ancestors,
                reserve_bytes,
                0,
                pool_free,
            );
            if decision.is_refusal() {
                return Err(FileSystemError::from(decision));
            }
        }
        if reserve_bytes > 0 {
            self.begin_range_mutation("allocate file range", reserve_bytes, reserve_bytes)?;
        }
        check_crash_hook(CrashInjectionPoint::OpAllocateBeforeSpaceUpdate);
        if reserve_bytes > 0 {
            self.filesystem
                .state
                .quota_table
                .apply_delta(inode_ancestors, reserve_bytes, 0);
        }
        // Accumulate space delta: fallocate is a reservation
        if reserve_bytes > 0 {
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(SpaceDelta::new_reservation(reserve_bytes));
            for (range_offset, range_length) in &reservation_ranges {
                let _ = self.filesystem.extent_allocator.allocate_unwritten_extent(
                    inode_id.0,
                    *range_offset,
                    *range_length,
                    None,
                    self.filesystem.commit_group.current_commit_group().0,
                );
            }
            // Capacity reservation was committed inline before fallocate.
            // Later fallocate errors roll back through the mutation snapshot.
            {
                let mut tracker = self
                    .filesystem
                    .writeback_range_tracker
                    .lock()
                    .expect("locked");
                for (range_offset, range_length) in &reservation_ranges {
                    tracker.mark_dirty(inode_id, *range_offset, *range_length);
                }
            }
            self.filesystem.state.dirty_extent_maps.insert(inode_id);
        }
        let committed = self.committed_inode_record(inode_id)?;
        let new_size = committed.size.max(end);
        let _ = self.rewrite_content_with_overlay(inode_id, committed, 0, &[], new_size, true)?;
        let result = self.committed_inode_record(inode_id)?;
        // Intent-log: record fallocate for crash-recovery replay.
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Fallocate {
                    ino: inode_id.get(),
                    offset,
                    length,
                    mode: 0,
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });
        Ok(result)
    }

    pub fn fallocate_keep_size(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("allocate file range without extending size")?;
        self.reserve_unwritten(path, offset, length)
    }

    /// Reserve space for future writes without changing file size.
    ///
    /// Equivalent to `fallocate(FALLOC_FL_KEEP_SIZE)`: allocates
    /// Unwritten extents in the extent map and accounts for the
    /// reserved space, but does not write zeros, extend the file
    /// size, or modify content.
    ///
    /// This is the KEEP_SIZE half of the fallocate implementation;
    /// default (mode 0) allocate-and-extend uses `fallocate_file`.
    pub fn reserve_unwritten(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let inode_ancestors = self.quota_ancestor_chain_for_parts(&parts);
        self.reserve_unwritten_by_inode_with_ancestors(
            inode_id,
            &inode_ancestors,
            path,
            offset,
            length,
        )
    }

    pub(crate) fn reserve_unwritten_by_inode(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let inode_ancestors = self.quota_ancestors_for_inode(inode_id);
        self.reserve_unwritten_by_inode_with_ancestors(
            inode_id,
            &inode_ancestors,
            &format!("inode:{}", inode_id.get()),
            offset,
            length,
        )
    }

    fn reserve_unwritten_by_inode_with_ancestors(
        &mut self,
        inode_id: InodeId,
        inode_ancestors: &[InodeId],
        target: &str,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("reserve unwritten file range by inode")?;
        let record = self.inode(inode_id)?.clone();
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        if length == 0 {
            return Ok(record);
        }
        self.flush_write_buffer(inode_id)?;
        let record = self.committed_inode_record(inode_id)?;
        let end = offset
            .checked_add(length)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        let _end_len =
            usize::try_from(end).map_err(|_| FileSystemError::SizeOverflow { requested: end })?;

        let reservation_ranges = self.unaccounted_extent_ranges(inode_id, offset, length);
        let reserve_bytes = reservation_ranges.iter().try_fold(0_u64, |sum, (_, len)| {
            sum.checked_add(*len).ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })
        })?;

        // Quota and admission checks cover only holes that will become
        // UNWRITTEN reservations. Existing DATA/UNWRITTEN extents already
        // consumed quota and capacity when they were first allocated.
        if reserve_bytes > 0 {
            let pool_free = self.pool_free_bytes_for_quota();
            let decision = self.filesystem.state.quota_table.check_delta(
                inode_ancestors,
                reserve_bytes,
                0,
                pool_free,
            );
            if decision.is_refusal() {
                return Err(FileSystemError::from(decision));
            }
        }

        if reserve_bytes > 0 {
            self.begin_range_mutation("reserve unwritten file range", reserve_bytes, reserve_bytes)?;
        }

        check_crash_hook(CrashInjectionPoint::OpAllocateBeforeSpaceUpdate);

        // Create UNWRITTEN extents only for holes in the requested range.
        // Existing DATA extents keep their data authority; existing UNWRITTEN
        // extents keep their original reservation accounting.
        for (range_offset, range_length) in &reservation_ranges {
            let _ = self.filesystem.extent_allocator.allocate_unwritten_extent(
                inode_id.0,
                *range_offset,
                *range_length,
                None,
                self.filesystem.commit_group.current_commit_group().0,
            );
        }

        if reserve_bytes > 0 {
            self.filesystem
                .state
                .quota_table
                .apply_delta(inode_ancestors, reserve_bytes, 0);
        }

        if reserve_bytes > 0 {
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(SpaceDelta::new_reservation(reserve_bytes));
            // Capacity reservation was committed inline before the operation.
            // Statfs derivation reflects the committed bytes.
            {
                let mut tracker = self
                    .filesystem
                    .writeback_range_tracker
                    .lock()
                    .expect("locked");
                for (range_offset, range_length) in &reservation_ranges {
                    tracker.mark_dirty(inode_id, *range_offset, *range_length);
                }
            }
            self.filesystem.state.dirty_extent_maps.insert(inode_id);
        }
        let result = if reserve_bytes > 0 {
            let committed = self.committed_inode_record(inode_id)?;
            self.rewrite_content_with_overlay(inode_id, committed, 0, &[], record.size, true)?
        } else {
            record
        };
        // Intent-log: record fallocate with KEEP_SIZE for crash-recovery replay.
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Fallocate {
                    ino: inode_id.get(),
                    offset,
                    length,
                    mode: FALLOC_FL_KEEP_SIZE as i32,
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });
        Ok(result)
    }

    pub fn truncate_file(&mut self, path: impl AsRef<str>, size: u64) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.truncate_file_by_inode_with_target(inode_id, path, size)
    }

    pub(crate) fn truncate_file_by_inode(
        &mut self,
        inode_id: InodeId,
        size: u64,
    ) -> Result<InodeRecord> {
        self.truncate_file_by_inode_with_target(
            inode_id,
            &format!("inode:{}", inode_id.get()),
            size,
        )
    }

    fn truncate_file_by_inode_with_target(
        &mut self,
        inode_id: InodeId,
        target: &str,
        size: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("truncate file by inode")?;
        let kind = self.inode(inode_id)?.kind();
        if kind != NodeKind::File {
            if kind == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind,
            });
        }
        let _new_len =
            usize::try_from(size).map_err(|_| FileSystemError::SizeOverflow { requested: size })?;
        // The path and inode entrypoints must both isolate zero truncates:
        // even an empty rewrite can fail before root selection. Drain only
        // earlier acknowledged work, before this request can join its delta.
        if size == 0
            && !self.filesystem.in_transaction
            && self.filesystem.mutation_delta.is_some()
            && self.store.pool().has_single_raw_checkpoint_inventory()
            && !self.filesystem.buffered_write_base_records.contains_key(&inode_id)
            && self.inode(inode_id)?.size != 0
        {
            self.commit_with_cleanup()?;
        }
        let record = self.inode(inode_id)?.clone();
        let old_effective_size = self.effective_file_size(inode_id);
        self.materialize_shrink_before_growth(inode_id, old_effective_size, size)?;
        let has_pending_content = self
            .filesystem
            .buffered_write_base_records
            .contains_key(&inode_id);
        let pending_record = has_pending_content.then_some(record.clone());
        if has_pending_content && size != old_effective_size {
            // Plan against the requested EOF before discarding bytes or
            // publishing a larger last chunk. A refusal preserves the file.
            self.resize_buffered_epoch(inode_id, size)?;
        }
        // Keep an ordinary buffered write plus its following truncate in the
        // same open content epoch. Explicit durability, clean close, writeback
        // thresholds, and commit-group pressure still materialize that epoch
        // before publishing its root. A truncate without buffered content
        // retains the immediate rewrite path below.
        if !has_pending_content {
            self.flush_write_buffer(inode_id)?;
        }
        if size < old_effective_size {
            if has_pending_content {
                let _ = self.truncate_pending_write_buffer_for_inode(inode_id, size);
            } else {
                self.truncate_dirty_write_buffer_for_inode(inode_id, size);
            }
            self.clear_writeback_ranges_from(inode_id, size);
        }
        let record = self.committed_inode_record(inode_id)?;
        let old_size = record.size.max(old_effective_size);
        let mut committed_truncate_only = false;
        if size < old_size {
            let truncated_len = old_size - size;
            let (data_bytes, reserved_bytes) =
                self.accounted_extent_bytes(inode_id, size, truncated_len);
            let freed_bytes = data_bytes.saturating_add(reserved_bytes);
            let truncates_committed_record = record.size > size;

            if freed_bytes > 0 || truncates_committed_record {
                self.begin_mutation("truncate file")?;
                if data_bytes > 0 && truncates_committed_record {
                    self.record_reclaim_delta(inode_id, data_bytes);
                }
                if freed_bytes > 0 {
                    let _ = self
                        .extent_allocator
                        .free_extent(inode_id.0, size, truncated_len);
                    self.filesystem.state.dirty_extent_maps.insert(inode_id);
                    self.filesystem.dataset_capacity.record_free(freed_bytes);
                    self.filesystem
                        .state
                        .space_accounting
                        .accumulate_delta(SpaceDelta::new_punch_hole(data_bytes, reserved_bytes));
                    self.filesystem
                        .state
                        .space_accounting
                        .track_physical_free(data_bytes);
                    if record.size == size {
                        self.mark_inode_content_dirty(inode_id);
                        committed_truncate_only = true;
                    }
                }
                // Also remove intent log entries for this inode so the
                // fsync fast path does not replay pre-truncation writes.
                self.filesystem
                    .intent_log
                    .remove_entries_for_inode_from_store(
                        inode_id,
                        self.store.pool_mut().raw_primary_store_mut(),
                    );
            }
        }
        let result = if let Some(mut pending_record) = pending_record {
            self.begin_mutation("truncate buffered file")?;
            let tick = self.bump_generation();
            pending_record.size = size;
            pending_record.data_version = tick;
            pending_record.metadata_version = tick;
            Self::advance_subtree_revision(&mut pending_record);
            self.mark_inode_metadata_dirty(inode_id);
            Arc::make_mut(&mut self.filesystem.state.inodes)
                .insert(inode_id, pending_record.clone());
            self.filesystem
                .inode_cache
                .borrow_mut()
                .invalidate(inode_id);
            self.mark_inode_content_dirty(inode_id);
            let write_buffer_config = self.filesystem.write_buffer_config.clone();
            self.filesystem
                .write_buffers
                .entry(inode_id)
                .or_insert_with(|| WriteBuffer::new(write_buffer_config));
            self.commit_mutation(pending_record)?
        } else if record.size == size {
            if committed_truncate_only {
                self.commit_mutation(record)?
            } else {
                record
            }
        } else {
            self.rewrite_content_with_overlay(inode_id, record, 0, &[], size, true)?
        };
        if !has_pending_content {
            self.truncate_dirty_write_buffer_for_inode(inode_id, size);
        }
        // ── Intent-log: record truncate for crash recovery replay ──
        // Record the truncate after all extent and write-buffer mutations
        // are applied so that a crash before the next txg commit will replay
        // this truncate and restore the correct file size.
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Truncate {
                    ino: inode_id.get(),
                    new_size: size,
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });
        Ok(result)
    }
    /// Free extents in the given byte range for a block-level inode, updating
    /// the spacemap and reclaim ledger. This is the block-device discard path:
    /// no path resolution, no namespace mutation — just extent deallocation.
    ///
    /// Returns the number of bytes freed (may be less than  if the
    /// range extends past allocated extents).
    pub fn free_extent_range(
        &mut self,
        inode_id: InodeId,
        byte_offset: u64,
        byte_len: u64,
    ) -> Result<u64> {
        self.ensure_mutation_allowed("free mounted extent range")?;
        if byte_len == 0 {
            return Ok(0);
        }
        // Flush pending writes so content-layout reads are coherent.
        self.flush_write_buffer(inode_id)?;

        // Read the inode record so we can clamp to file size.
        // If the inode does not exist, return 0 (caller may be
        // operating on a stale block-device mapping).
        let record = match self.inode(inode_id) {
            Ok(rec) => rec.clone(),
            Err(_) => return Ok(0),
        };
        if record.kind() != NodeKind::File {
            return Err(FileSystemError::NotFile {
                path: format!("inode:{}", inode_id.get()),
                kind: record.kind(),
            });
        }
        // Clamp to file size.
        if byte_offset >= record.size {
            return Ok(0);
        }
        let effective_length = record.size.saturating_sub(byte_offset).min(byte_len);

        // Bump generation and data version so the content-layout rewrite
        // is visible to concurrent readers via the version-oriented key.
        let tick = self.bump_generation();
        let mut updated = record.clone();
        updated.data_version = tick;
        updated.metadata_version = tick;
        Self::advance_subtree_revision(&mut updated);

        // Free logical extents in the extent allocator.
        let freed =
            match self
                .extent_allocator
                .free_extent(inode_id.0, byte_offset, effective_length)
            {
                Ok(()) => effective_length,
                Err(_) => 0u64,
            };
        if freed == 0 {
            return Ok(0);
        }
        // Zero the content range in the object store via punch_hole_content.
        // This ensures subsequent reads return zeros for the freed range.
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        let pool_store = self.store.pool_mut().pool_store_mut();
        let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
        #[cfg(feature = "quorum-write")]
        let quorum_store = None; // block-device discard is a local operation.
        crate::content::punch_hole_content(PunchHoleContent {
            store: &mut content_store,
            inode_id,
            old_record: &record,
            new_record: &updated,
            hole_offset: byte_offset,
            hole_length: effective_length,
            #[cfg(feature = "quorum-write")]
            quorum_store,
            compression_policy: &self.filesystem.content_compression_policy,
        })?;

        // Update the inode record in the inode table.
        self.update_inode_record(inode_id, updated)?;
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.mark_inode_content_dirty(inode_id);

        self.filesystem.state.dirty_extent_maps.insert(inode_id);
        self.filesystem
            .state
            .space_accounting
            .accumulate_delta(SpaceDelta::new_free(freed));
        self.filesystem
            .state
            .space_accounting
            .track_physical_free(freed);
        self.record_reclaim_delta(inode_id, freed);

        Ok(freed)
    }

    /// Deallocate content chunks in the specified range, creating a sparse hole.
    ///
    /// Equivalent to `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)`:
    /// the inode size is unchanged, but chunks in [offset, offset+length) are
    /// removed from the object store. Reads in the punched range return zeros.
    ///
    /// If the hole extends beyond the current file size, the file is not enlarged;
    /// only the overlapping portion is punched.
    pub fn punch_hole(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.punch_hole_by_inode_with_target(inode_id, path, offset, length)
    }

    pub(crate) fn punch_hole_by_inode(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.punch_hole_by_inode_with_target(
            inode_id,
            &format!("inode:{}", inode_id.get()),
            offset,
            length,
        )
    }

    fn punch_hole_by_inode_with_target(
        &mut self,
        inode_id: InodeId,
        target: &str,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("punch file hole by inode")?;
        let logical_size = self.effective_file_size(inode_id);
        let record = self.committed_inode_record(inode_id)?;
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        let length = if length == 0 {
            return Ok(self.adjust_for_write_buffer(inode_id, record));
        } else {
            length
        };
        // Clamp to file size — punching past EOF is a no-op for the tail
        if offset >= logical_size {
            return Ok(self.adjust_for_write_buffer(inode_id, record));
        }
        let effective_length = logical_size.saturating_sub(offset).min(length);
        // Hole punch is a new content-version boundary. Materialize the
        // complete accepted write epoch first so the punch cannot publish a
        // manifest from the Pool base while retaining a newer buffered inode
        // identity for later writeback.
        self.flush_write_buffer(inode_id)?;
        let record = self.committed_inode_record(inode_id)?;

        // Accumulate space delta only for extents that actually existed in the
        // punched range. Sparse holes must stay accounting-neutral.
        if effective_length > 0 {
            self.begin_mutation("punch file hole")?;
            let (data_bytes, reserved_bytes) =
                self.accounted_extent_bytes(inode_id, offset, effective_length);
            let freed_bytes = data_bytes.saturating_add(reserved_bytes);
            if data_bytes > 0 {
                self.record_reclaim_delta(inode_id, data_bytes);
            }
            let _ = self
                .extent_allocator
                .free_extent(inode_id.0, offset, effective_length);
            self.filesystem.state.dirty_extent_maps.insert(inode_id);
            if freed_bytes > 0 {
                self.filesystem
                    .state
                    .space_accounting
                    .accumulate_delta(SpaceDelta::new_punch_hole(data_bytes, reserved_bytes));
                self.filesystem
                    .state
                    .space_accounting
                    .track_physical_free(data_bytes);
                // Track freed bytes in the filesystem dataset projection.
                self.filesystem.dataset_capacity.record_free(freed_bytes);
            }
            // Intent-log: record punch_hole for crash-recovery replay.
            let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
                let _frame = buf.append(
                    tidefs_intent_log::IntentLogRecord::Fallocate {
                        ino: inode_id.get(),
                        offset,
                        length: effective_length,
                        mode: (FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE) as i32,
                    },
                    0, // txg_id assigned by TxgCoordinator at drain time
                );
            });
        }
        let tick = self.bump_generation();
        let mut updated = record.clone();
        updated.data_version = tick;
        updated.metadata_version = tick;
        Self::advance_subtree_revision(&mut updated);
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        let pool_store = self.store.pool_mut().pool_store_mut();
        let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
        // Size is preserved (KEEP_SIZE semantics)
        punch_hole_content(PunchHoleContent {
            store: &mut content_store,
            inode_id,
            old_record: &record,
            new_record: &updated,
            hole_offset: offset,
            hole_length: effective_length,
            #[cfg(feature = "quorum-write")]
            quorum_store: self.filesystem.quorum_store.as_mut(),
            compression_policy: &self.filesystem.content_compression_policy,
        })?;
        // Capture old record in mutation delta BEFORE replacing it
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, updated.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.mark_inode_content_dirty(inode_id);
        self.discard_dirty_write_buffer_range(inode_id, offset, effective_length);
        self.filesystem
            .writeback_range_tracker
            .lock()
            .expect("locked")
            .clear_range(inode_id, offset, effective_length);
        self.commit_mutation(updated)
    }

    /// Derive the live file's data ranges from its Pool-readable manifest and
    /// exact dirty-buffer overlay.
    pub(crate) fn mounted_data_ranges(&self, inode_id: InodeId) -> Result<Vec<(u64, u64)>> {
        let live = self.inode(inode_id)?;
        if !live.is_file_like() {
            return Err(FileSystemError::NotFile {
                path: format!("inode:{}", inode_id.get()),
                kind: live.kind(),
            });
        }
        let live_size = live.size;
        if live_size == 0 {
            return Ok(Vec::new());
        }

        let committed = self.committed_inode_record(inode_id)?;
        let mut ranges = Vec::new();
        if committed.size > 0 {
            match self.read_committed_content_layout(inode_id, &committed)? {
                ContentLayout::Inline(content) => {
                    let content_len = u64::try_from(content.bytes.len()).map_err(|_| {
                        FileSystemError::SizeOverflow {
                            requested: u64::MAX,
                        }
                    })?;
                    let end = content_len.min(committed.size).min(live_size);
                    if end > 0 {
                        ranges.push((0, end));
                    }
                }
                ContentLayout::Chunked(manifest) => {
                    let chunk_size = u64::from(manifest.chunk_size);
                    for chunk_ref in manifest.chunks.iter().filter(|chunk| !chunk.is_hole()) {
                        let start = chunk_ref.chunk_index.checked_mul(chunk_size).ok_or(
                            FileSystemError::SizeOverflow {
                                requested: u64::MAX,
                            },
                        )?;
                        let end = start
                            .checked_add(u64::from(chunk_ref.len))
                            .ok_or(FileSystemError::SizeOverflow {
                                requested: u64::MAX,
                            })?
                            .min(committed.size)
                            .min(live_size);
                        if start < end {
                            ranges.push((start, end));
                        }
                    }
                }
            }
        }
        if let Some(buffer) = self.filesystem.write_buffers.get(&inode_id) {
            ranges.extend(
                buffer
                    .dirty_ranges()
                    .into_iter()
                    .filter_map(|(start, end)| {
                        let end = end.min(live_size);
                        (start < end).then_some((start, end))
                    }),
            );
        }
        Ok(Self::coalesce_byte_ranges(ranges))
    }

    /// Query the canonical live data ranges for the next hole at or after
    /// `offset`.
    pub fn find_next_hole_offset(&self, inode_id: InodeId, offset: u64) -> Result<u64> {
        let file_size = self.inode(inode_id)?.size;
        if offset >= file_size {
            return Ok(file_size);
        }
        let mut cursor = offset;
        for (start, end) in self.mounted_data_ranges(inode_id)? {
            if end <= cursor {
                continue;
            }
            if cursor < start {
                return Ok(cursor);
            }
            cursor = cursor.max(end);
        }
        Ok(cursor.min(file_size))
    }

    /// Query the canonical live data ranges for the next data byte at or after
    /// `offset`.
    pub fn find_next_data_offset(&self, inode_id: InodeId, offset: u64) -> Result<Option<u64>> {
        let file_size = self.inode(inode_id)?.size;
        if offset >= file_size {
            return Ok(None);
        }
        for (start, end) in self.mounted_data_ranges(inode_id)? {
            if end <= offset {
                continue;
            }
            return Ok(Some(offset.max(start)));
        }
        Ok(None)
    }

    /// Write zeros to a range within the file without changing file size.
    ///
    /// Equivalent to `fallocate(FALLOC_FL_ZERO_RANGE)`: bytes in
    /// [offset, offset+length) are set to zero. Unlike `punch_hole`,
    /// this writes actual zero bytes (allocating space if needed) rather than
    /// deallocating chunks. If the range extends beyond the current file size,
    /// it is clamped to the file size (KEEP_SIZE semantics).
    ///
    /// If `offset` is past end-of-file, the call is a no-op and returns the
    /// current record unchanged.
    pub fn zero_range(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.zero_range_by_inode_with_target(inode_id, path, offset, length)
    }

    pub(crate) fn zero_range_by_inode(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.zero_range_by_inode_with_target(
            inode_id,
            &format!("inode:{}", inode_id.get()),
            offset,
            length,
        )
    }

    fn zero_range_by_inode_with_target(
        &mut self,
        inode_id: InodeId,
        target: &str,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("zero file range by inode")?;
        let logical_size = self.effective_file_size(inode_id);
        let record = self.committed_inode_record(inode_id)?;
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        if length == 0 {
            return Ok(self.adjust_for_write_buffer(inode_id, record));
        }
        // Clamp to file size — zeroing past EOF is a no-op
        if offset >= logical_size {
            return Ok(self.adjust_for_write_buffer(inode_id, record));
        }
        let effective_length = (logical_size.saturating_sub(offset)).min(length);
        if effective_length == 0 {
            return Ok(self.adjust_for_write_buffer(inode_id, record));
        }
        // Zero range is a new content-version boundary. Materialize the
        // complete accepted write epoch first so the zeroing operation and
        // later writeback cannot publish from different Pool base records.
        self.flush_write_buffer(inode_id)?;
        let record = self.committed_inode_record(inode_id)?;
        let record_size = record.size;
        let (data_bytes, _reserved_bytes) =
            self.accounted_extent_bytes(inode_id, offset, effective_length);
        let materialized_data =
            self.content_range_has_materialized_data(inode_id, &record, offset, effective_length)?;
        let reservation_ranges = self.unaccounted_extent_ranges(inode_id, offset, effective_length);
        let unaccounted_hole_bytes =
            reservation_ranges.iter().try_fold(0_u64, |sum, (_, len)| {
                sum.checked_add(*len).ok_or(FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })
            })?;
        let newly_allocated_bytes = unaccounted_hole_bytes;
        let will_mutate_capacity_or_content =
            newly_allocated_bytes > 0 || data_bytes > 0 || materialized_data;
        if will_mutate_capacity_or_content {
            self.begin_range_mutation(
                "zero file range",
                newly_allocated_bytes,
                newly_allocated_bytes + data_bytes,
            )?;
        }

        if data_bytes == 0 && !materialized_data {
            if newly_allocated_bytes > 0 {
                let birth_txg = self.filesystem.commit_group.current_commit_group().0;
                for (range_offset, range_length) in &reservation_ranges {
                    let _ = self.filesystem.extent_allocator.allocate_unwritten_extent(
                        inode_id.0,
                        *range_offset,
                        *range_length,
                        None,
                        birth_txg,
                    );
                }
                self.filesystem
                    .state
                    .space_accounting
                    .accumulate_delta(SpaceDelta::new_reservation(newly_allocated_bytes));
                self.filesystem.state.dirty_extent_maps.insert(inode_id);
            }
            self.discard_dirty_write_buffer_range(inode_id, offset, effective_length);
            self.filesystem
                .writeback_range_tracker
                .lock()
                .expect("locked")
                .clear_range(inode_id, offset, effective_length);
            let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
                let _frame = buf.append(
                    tidefs_intent_log::IntentLogRecord::Fallocate {
                        ino: inode_id.get(),
                        offset,
                        length: effective_length,
                        mode: FALLOC_FL_ZERO_RANGE as i32,
                    },
                    0,
                );
            });
            if newly_allocated_bytes > 0 {
                return self.commit_mutation(record);
            }
            return Ok(self.adjust_for_write_buffer(inode_id, record));
        }

        let data_to_unwritten_bytes = data_bytes;
        let reserved_delta = data_to_unwritten_bytes.saturating_add(newly_allocated_bytes);
        if data_to_unwritten_bytes > 0 || reserved_delta > 0 {
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(SpaceDelta {
                    logical_used_delta: -(data_to_unwritten_bytes as i64),
                    reserved_delta: reserved_delta as i64,
                    ..SpaceDelta::ZERO
                });
        }
        let birth_txg = self.filesystem.commit_group.current_commit_group().0;
        let _ = self
            .extent_allocator
            .free_extent(inode_id.0, offset, effective_length);
        let _ = self.filesystem.extent_allocator.allocate_unwritten_extent(
            inode_id.0,
            offset,
            effective_length,
            None,
            birth_txg,
        );
        self.discard_dirty_write_buffer_range(inode_id, offset, effective_length);
        self.filesystem
            .writeback_range_tracker
            .lock()
            .expect("locked")
            .clear_range(inode_id, offset, effective_length);
        // Intent-log: record zero_range for crash-recovery replay.
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Fallocate {
                    ino: inode_id.get(),
                    offset,
                    length: effective_length,
                    mode: FALLOC_FL_ZERO_RANGE as i32,
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });
        self.filesystem.state.dirty_extent_maps.insert(inode_id);
        let tick = self.bump_generation();
        let mut updated = record.clone();
        updated.data_version = tick;
        updated.metadata_version = tick;
        Self::advance_subtree_revision(&mut updated);
        let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
        let pool_store = self.store.pool_mut().pool_store_mut();
        let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
        updated.size = record_size;
        punch_hole_content(PunchHoleContent {
            store: &mut content_store,
            inode_id,
            old_record: &record,
            new_record: &updated,
            hole_offset: offset,
            hole_length: effective_length,
            #[cfg(feature = "quorum-write")]
            quorum_store: self.filesystem.quorum_store.as_mut(),
            compression_policy: &self.filesystem.content_compression_policy,
        })?;
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, updated.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.mark_inode_content_dirty(inode_id);
        self.commit_mutation(updated)
    }

    /// Collapse a range of bytes within the file, shifting subsequent data
    /// left and reducing the file size.
    ///
    /// Equivalent to `fallocate(FALLOC_FL_COLLAPSE_RANGE)`: bytes in
    /// [offset, offset+length) are removed from the file, data after the
    /// collapsed range is shifted left by `length` bytes, and the file size
    /// decreases by `length`.
    ///
    /// If the range extends beyond the current file size, it is clamped to
    /// EOF. A zero-length collapse is a no-op.
    pub fn collapse_range(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.collapse_range_by_inode_with_target(inode_id, path, offset, length)
    }

    pub(crate) fn collapse_range_by_inode(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.collapse_range_by_inode_with_target(
            inode_id,
            &format!("inode:{}", inode_id.get()),
            offset,
            length,
        )
    }

    fn collapse_range_by_inode_with_target(
        &mut self,
        inode_id: InodeId,
        target: &str,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("collapse file range by inode")?;
        // Flush any buffered writes before reading the record.
        self.flush_write_buffer(inode_id)?;
        let record = self.inode(inode_id)?.clone();
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        if length == 0 {
            return Ok(record);
        }
        if offset >= record.size {
            return Ok(record);
        }
        let effective_length = (record.size.saturating_sub(offset)).min(length);
        if effective_length == 0 {
            return Ok(record);
        }
        let old_content = self.read_content(inode_id, &record)?;
        let offset_usize = offset as usize;
        let eff_len_usize = effective_length as usize;
        // Build new content: prefix + tail shifted left
        let new_size = record.size - effective_length;
        let new_size_usize = new_size as usize;
        let mut new_content = Vec::with_capacity(new_size_usize);
        new_content.extend_from_slice(&old_content[..offset_usize]);
        let tail_start = offset_usize + eff_len_usize;
        if tail_start < old_content.len() {
            new_content.extend_from_slice(&old_content[tail_start..]);
        }
        // Accumulate space delta: collapse_range frees data bytes
        self.record_reclaim_delta(inode_id, effective_length);
        // collapse_range is a shrinking operation: no capacity reservation needed.
        let result = self.replace_content(inode_id, record, new_content)?;
        let _ = self
            .extent_allocator
            .free_extent(inode_id.0, offset, effective_length);
        self.filesystem.state.dirty_extent_maps.insert(inode_id);
        self.filesystem
            .state
            .space_accounting
            .accumulate_delta(SpaceDelta::new_free(effective_length));
        self.filesystem
            .state
            .space_accounting
            .track_physical_free(effective_length);
        // Track freed bytes in the filesystem dataset projection.
        self.filesystem
            .dataset_capacity
            .record_free(effective_length);
        // Intent-log: record collapse_range for crash-recovery replay.
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Fallocate {
                    ino: inode_id.get(),
                    offset,
                    length: effective_length,
                    mode: FALLOC_FL_COLLAPSE_RANGE as i32,
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });
        Ok(result)
    }

    /// Insert a zero-filled range at the given offset, shifting subsequent
    /// data right and increasing the file size.
    ///
    /// Equivalent to `fallocate(FALLOC_FL_INSERT_RANGE)`: `length` zero bytes
    /// are inserted at `offset`, data after `offset` is shifted right by
    /// `length` bytes, and the file size increases by `length`.
    ///
    /// If `offset` is beyond the current file size, the file is extended with
    /// zeros (equivalent to default-allocate). A zero-length insert is a
    /// no-op.
    pub fn insert_range(
        &mut self,
        path: impl AsRef<str>,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let inode_ancestors = self.quota_ancestor_chain_for_parts(&parts);
        self.insert_range_by_inode_with_ancestors(inode_id, &inode_ancestors, path, offset, length)
    }

    pub(crate) fn insert_range_by_inode(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        let inode_ancestors = self.quota_ancestors_for_inode(inode_id);
        self.insert_range_by_inode_with_ancestors(
            inode_id,
            &inode_ancestors,
            &format!("inode:{}", inode_id.get()),
            offset,
            length,
        )
    }

    fn insert_range_by_inode_with_ancestors(
        &mut self,
        inode_id: InodeId,
        inode_ancestors: &[InodeId],
        target: &str,
        offset: u64,
        length: u64,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("insert file range by inode")?;
        // Flush any buffered writes before reading the record.
        self.flush_write_buffer(inode_id)?;
        let record = self.inode(inode_id)?.clone();
        if record.kind() != NodeKind::File {
            if record.kind() == NodeKind::Dir {
                return Err(FileSystemError::IsDirectory {
                    path: target.to_string(),
                });
            }
            return Err(FileSystemError::NotFile {
                path: target.to_string(),
                kind: record.kind(),
            });
        }
        if length == 0 {
            return Ok(record);
        }
        // If offset is beyond EOF, extend the file with zeros
        let old_content = if offset >= record.size {
            self.read_content(inode_id, &record).unwrap_or_default()
        } else {
            self.read_content(inode_id, &record)?
        };
        let offset_usize = (offset as usize).min(old_content.len());
        let length_usize = length as usize;
        let new_size = if offset >= record.size {
            offset + length
        } else {
            record.size + length
        };
        let new_size_usize = new_size as usize;
        // Check quota for the increase
        let old_grains = crate::quota::allocation_grains_for_len(record.size);
        let new_grains = crate::quota::allocation_grains_for_len(new_size);
        let delta_bytes = new_grains.saturating_sub(old_grains);
        if delta_bytes > 0 {
            let pool_free = self.pool_free_bytes_for_quota();
            let decision = self.filesystem.state.quota_table.check_delta(
                inode_ancestors,
                delta_bytes,
                0,
                pool_free,
            );
            if decision.is_refusal() {
                return Err(FileSystemError::from(decision));
            }
        }
        // Build new content: prefix + zeros + tail shifted right
        let mut new_content = vec![0u8; new_size_usize];
        new_content[..offset_usize].copy_from_slice(&old_content[..offset_usize]);
        if offset_usize < old_content.len() {
            let tail_len = old_content.len() - offset_usize;
            new_content[offset_usize + length_usize..offset_usize + length_usize + tail_len]
                .copy_from_slice(&old_content[offset_usize..]);
        }
        // Capacity reservation: reserve and commit bytes for the inserted range.
        if length > 0 {
            let handle = self.reserve_with_hierarchy(length)?;
            handle.commit();
        }
        // Compute BLAKE3 hash before content is moved into replace_content.
        let insert_hash = blake3::hash(&new_content);
        let result = self.replace_content(inode_id, record, new_content)?;
        // Apply quota delta
        if delta_bytes > 0 {
            self.filesystem
                .state
                .quota_table
                .apply_delta(inode_ancestors, delta_bytes, 0);
        }
        // Accumulate space delta: insert_range allocates new bytes
        self.filesystem
            .state
            .space_accounting
            .accumulate_delta(SpaceDelta::new_write(length));
        self.filesystem
            .state
            .space_accounting
            .track_physical_write(length);
        // Capacity reservation was committed inline before replace_content.
        let _ = self
            .extent_allocator
            .allocate_extent(inode_id.0, offset, length, None);
        // Finalize inserted extents with BLAKE3 hash of the new content.
        let birth_txg = self.filesystem.commit_group.current_commit_group().0;
        let _ = self.filesystem.extent_allocator.finalize_data_extent(
            inode_id.0,
            offset,
            length,
            *insert_hash.as_bytes(),
            birth_txg,
        );
        self.filesystem
            .writeback_range_tracker
            .lock()
            .expect("locked")
            .mark_dirty(inode_id, offset, length);
        // Intent-log: record insert_range for crash-recovery replay.
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Fallocate {
                    ino: inode_id.get(),
                    offset,
                    length,
                    mode: FALLOC_FL_INSERT_RANGE as i32,
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });
        self.filesystem.state.dirty_extent_maps.insert(inode_id);
        Ok(result)
    }

    pub fn unlink(&mut self, path: impl AsRef<str>) -> Result<()> {
        self.ensure_mutation_allowed("unlink mounted namespace entry")?;
        let path = path.as_ref();

        // ── Namespace-level pre-check (reuse namespace module) ──────
        let pre = crate::namespace::unlink::pre_check(
            &self.filesystem.state.inodes,
            &self.filesystem.state.directories,
            path,
        )?;
        debug_assert_eq!(
            pre.target_inode_id,
            self.dir_entry_by_inode(pre.parent_id, &pre.name, path)?
                .ok_or_else(|| FileSystemError::NotFound {
                    path: path.to_string(),
                })?
                .inode_id
        );
        self.unlink_child_by_inode(pre.parent_id, &pre.name, path)
    }

    pub(crate) fn unlink_child_by_inode(
        &mut self,
        parent_id: InodeId,
        name: &[u8],
        path_for_error: &str,
    ) -> Result<()> {
        self.unlink_child_by_inode_with_retention(parent_id, name, path_for_error, false)
    }

    /// Remove a namespace entry while retaining a last-link inode for live
    /// file handles. The inode, content layout, xattrs, capacity charge, and
    /// sparse extent state remain in the canonical mounted filesystem until
    /// [`finalize_orphan_inode`](Self::finalize_orphan_inode) runs on last
    /// close. A crash leaves the committed `nlink == 0` inode for mount-time
    /// orphan recovery.
    pub(crate) fn unlink_child_retaining_inode(
        &mut self,
        parent_id: InodeId,
        name: &[u8],
        path_for_error: &str,
    ) -> Result<()> {
        self.unlink_child_by_inode_with_retention(parent_id, name, path_for_error, true)
    }

    fn unlink_child_by_inode_with_retention(
        &mut self,
        parent_id: InodeId,
        name: &[u8],
        path_for_error: &str,
        retain_last_link_inode: bool,
    ) -> Result<()> {
        self.ensure_mutation_allowed("unlink mounted namespace child")?;
        let entry = self
            .dir_entry_by_inode(parent_id, name, path_for_error)?
            .ok_or_else(|| FileSystemError::NotFound {
                path: path_for_error.to_string(),
            })?;
        self.flush_file_write_buffer_for_entry(&entry)?;
        let record = self.inode(entry.inode_id)?.clone();
        if record.kind() == NodeKind::Dir {
            return Err(FileSystemError::IsDirectory {
                path: path_for_error.to_string(),
            });
        }

        let was_multilinked = record.nlink > 1;
        let mut orphan_md_permit = if was_multilinked {
            None
        } else {
            Some(self.admit_namespace_mutation()?)
        };

        self.begin_namespace_mutation("unlink namespace child", &mut orphan_md_permit)?;
        // Accumulate space delta for unlink only when this removes the last link.
        // File size can include sparse holes; only data extents release logical
        // bytes, while unwritten extents release reservation bytes.
        if !was_multilinked && !retain_last_link_inode && record.size > 0 {
            let (data_bytes, reserved_bytes) =
                self.accounted_extent_bytes(entry.inode_id, 0, record.size);
            let projected = self
                .state
                .space_accounting
                .projected_counters_after_pending();
            let logical_free = data_bytes.min(projected.logical_used_bytes);
            let reserved_free = reserved_bytes.min(projected.reserved_bytes);
            if logical_free > 0 || reserved_free > 0 {
                self.filesystem
                    .state
                    .space_accounting
                    .accumulate_delta(SpaceDelta::new_punch_hole(logical_free, reserved_free));
            }
            let physical_free = data_bytes.saturating_add(reserved_bytes);
            if physical_free > 0 {
                self.filesystem
                    .state
                    .space_accounting
                    .track_physical_free(physical_free);
                self.filesystem.dataset_capacity.record_free(physical_free);
            }
        }
        // Re-verify parent exists after lock acquisition
        if !self.filesystem.state.inodes.contains_key(&parent_id) {
            let release_result =
                self.release_optional_metadata_admission_permit(orphan_md_permit.take());
            self.rollback_mutation_delta();
            release_result?;
            return Err(FileSystemError::NotFound {
                path: path_for_error.to_string(),
            });
        }
        let tick = self.bump_generation();
        // Intent-log: record unlink before mutation
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Unlink {
                    parent: parent_id.get(),
                    name: name.to_vec(),
                    ino: entry.inode_id.get(),
                },
                0,
            );
        });
        // Capture old state in mutation delta BEFORE mutating
        self.mark_inode_metadata_dirty(entry.inode_id);
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);
        if let Err(err) = self.remove_directory_entry(parent_id, name, tick) {
            let release_result =
                self.release_optional_metadata_admission_permit(orphan_md_permit.take());
            self.rollback_mutation_delta();
            release_result?;
            return Err(err);
        }
        self.update_parent_metadata_timestamps(parent_id, tick);
        check_crash_hook(CrashInjectionPoint::OpUnlinkBeforeNlinkDecr);
        if was_multilinked {
            let mut updated = record;
            updated.nlink -= 1;
            updated.posix_time.ctime_ns = Self::next_metadata_ctime_ns(updated.posix_time.ctime_ns);
            updated.metadata_version = tick;
            let moved_inode_id = updated.inode_id;
            Arc::make_mut(&mut self.filesystem.state.inodes).insert(moved_inode_id, updated);
            self.filesystem
                .inode_cache
                .borrow_mut()
                .invalidate(moved_inode_id);
        } else {
            check_crash_hook(CrashInjectionPoint::OpUnlinkAfterNlinkZero);
            // Record nlink=0 in state so record_reclaim_delta can iterate
            // chunk keys for dedup refcount decrement (#6167).
            if let Some(stored) =
                Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&entry.inode_id)
            {
                stored.nlink = 0;
                stored.posix_time.ctime_ns =
                    Self::next_metadata_ctime_ns(stored.posix_time.ctime_ns);
                stored.metadata_version = tick;
                Self::advance_subtree_revision(stored);
            }
            self.filesystem
                .inode_cache
                .borrow_mut()
                .invalidate(entry.inode_id);
            if retain_last_link_inode {
                // The selected root may still carry this zero-link inode.
                // Closed-file deletion removes the inode and durably queues
                // its reclaim work; it does not leave an orphan to recover.
                self.filesystem
                    .orphan_index
                    .lock()
                    .unwrap()
                    .insert(entry.inode_id.get());
            }
            self.release_optional_metadata_admission_permit(orphan_md_permit.take())?;
            if retain_last_link_inode {
                return self.commit_mutation(());
            }
            self.record_reclaim_delta(entry.inode_id, record.size);
            self.record_inode_tombstone(entry.inode_id);
            // Clear extended attributes before removing the inode record.
            // Although the entire InodeRecord (which owns xattrs) is removed,
            // this ensures consistent cleanup and satisfies the xattr teardown
            // contract required by the VFS engine bridge.
            if let Some(stored) =
                Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&entry.inode_id)
            {
                stored.xattrs.clear();
            }
            self.page_cache_evict_inode_unchecked(entry.inode_id);
            Arc::make_mut(&mut self.filesystem.state.inodes).remove(&entry.inode_id);
            self.forget_removed_inode_state(entry.inode_id);
        }
        self.commit_mutation(())
    }

    fn account_final_orphan_release(&mut self, record: &InodeRecord) {
        if record.size == 0 {
            return;
        }
        let (data_bytes, reserved_bytes) =
            self.accounted_extent_bytes(record.inode_id, 0, record.size);
        let projected = self
            .state
            .space_accounting
            .projected_counters_after_pending();
        let logical_free = data_bytes.min(projected.logical_used_bytes);
        let reserved_free = reserved_bytes.min(projected.reserved_bytes);
        if logical_free > 0 || reserved_free > 0 {
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(SpaceDelta::new_punch_hole(logical_free, reserved_free));
        }
        let physical_free = data_bytes.saturating_add(reserved_bytes);
        if physical_free > 0 {
            self.filesystem
                .state
                .space_accounting
                .track_physical_free(physical_free);
            self.filesystem.dataset_capacity.record_free(physical_free);
        }
    }

    /// Finalize a retained `nlink == 0` inode after its last live handle
    /// closes. Exact Pool reclaim entries are recorded before the inode is
    /// removed from the next committed root; the orphan marker is retired only
    /// after state no longer carries the inode.
    pub(crate) fn finalize_orphan_inode(&mut self, inode_id: InodeId) -> Result<bool> {
        self.ensure_mutation_allowed("finalize mounted orphan inode")?;
        self.flush_write_buffer(inode_id)?;
        let record = match self.inode(inode_id) {
            Ok(record) => record,
            Err(FileSystemError::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        if record.nlink != 0 {
            return Ok(false);
        }
        if record.kind() == NodeKind::Dir {
            let directory = self.filesystem.state.directories.get(&inode_id).ok_or(
                FileSystemError::CorruptState {
                    reason: "refusing to finalize zero-link directory without directory state",
                },
            )?;
            if !directory.is_empty() {
                return Err(FileSystemError::CorruptState {
                    reason: "refusing to finalize non-empty zero-link directory",
                });
            }
        }

        self.begin_mutation("finalize mounted orphan inode")?;
        self.mark_inode_metadata_dirty(inode_id);
        if record.kind() == NodeKind::Dir {
            self.mark_dir_dirty(inode_id);
            Arc::make_mut(&mut self.filesystem.state.directories).remove(&inode_id);
        }
        self.account_final_orphan_release(&record);
        self.record_reclaim_delta(inode_id, record.size);
        self.record_inode_tombstone(inode_id);
        if let Some(stored) = Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&inode_id) {
            stored.xattrs.clear();
        }
        self.page_cache_evict_inode_unchecked(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).remove(&inode_id);
        self.forget_removed_inode_state(inode_id);
        // Clearing the inode's previous dirty entries must not hide this
        // deletion from do_commit. Last close has no parent-name mutation.
        self.filesystem.state.dirty_inodes.insert(inode_id);
        let _ = self.queue_orphan_marker_retirement(inode_id)?;
        self.commit_mutation(())?;
        Ok(true)
    }

    pub fn remove_dir(&mut self, path: impl AsRef<str>) -> Result<()> {
        self.ensure_mutation_allowed("remove mounted directory")?;
        let path = path.as_ref();
        let (parent_id, name) = self.resolve_parent_and_name(path)?;
        self.remove_dir_child_by_inode(parent_id, &name, path)
    }

    pub(crate) fn remove_dir_child_by_inode(
        &mut self,
        parent_id: InodeId,
        name: &[u8],
        path_for_error: &str,
    ) -> Result<()> {
        self.ensure_mutation_allowed("remove directory child")?;
        let entry = self
            .dir_entry_by_inode(parent_id, name, path_for_error)?
            .ok_or_else(|| FileSystemError::NotFound {
                path: path_for_error.to_string(),
            })?;
        let record = self.inode(entry.inode_id)?.clone();
        if record.kind() != NodeKind::Dir {
            return Err(FileSystemError::NotDirectory {
                path: path_for_error.to_string(),
            });
        }
        let child_is_empty =
            if let Some(directory) = self.filesystem.state.directories.get(&entry.inode_id) {
                directory.is_empty()
            } else {
                self.directory(entry.inode_id, path_for_error)?.is_empty()
            };
        if !child_is_empty {
            return Err(FileSystemError::DirectoryNotEmpty {
                path: path_for_error.to_string(),
            });
        }

        // Record rmdir intent before mutation for crash recovery.
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Rmdir {
                    parent: parent_id.get(),
                    name: name.to_vec(),
                    ino: entry.inode_id.get(),
                },
                0, // txg_id assigned at drain time
            );
        });

        self.begin_mutation("remove directory child")?; // was: let previous_state = self.filesystem.state.clone()
                                                        // Re-verify parent exists after lock acquisition
        if !self.filesystem.state.inodes.contains_key(&parent_id) {
            self.rollback_mutation_delta();
            return Err(FileSystemError::NotFound {
                path: path_for_error.to_string(),
            });
        }
        // Capture the parent namespace and both inode records before removal.
        // The empty child directory is a real persisted object and must be
        // restored along with its inode when publication fails.
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);
        self.mark_dir_dirty(entry.inode_id);
        self.mark_inode_metadata_dirty(entry.inode_id);
        let tick = self.bump_generation();
        if let Err(err) = self.remove_directory_entry(parent_id, name, tick) {
            self.rollback_mutation_delta();
            return Err(err);
        }
        self.update_parent_metadata_for_subdir_remove(parent_id, tick);
        Arc::make_mut(&mut self.filesystem.state.directories).remove(&entry.inode_id);
        // Clear extended attributes before removing the inode record.
        // Although the entire InodeRecord (which owns xattrs) is removed,
        // this ensures consistent cleanup and satisfies the xattr teardown
        // contract required by the VFS engine bridge.
        if let Some(stored) =
            Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&entry.inode_id)
        {
            stored.xattrs.clear();
        }
        Arc::make_mut(&mut self.filesystem.state.inodes).remove(&entry.inode_id);
        self.forget_removed_inode_state(entry.inode_id);
        self.commit_mutation(())
    }

    /// Attach a metadata-level intent-log buffer for crash-safe namespace operations.
    ///
    /// When set, rename, link, unlink, create, and other namespace mutations log
    /// records before executing the in-memory mutation, enabling crash recovery replay.
    #[cfg(test)]
    pub(crate) fn set_intent_log_buffer(
        &mut self,
        buffer: std::sync::Arc<tidefs_intent_log::IntentLogBuffer>,
    ) -> Result<()> {
        self.ensure_mutation_allowed("set mounted namespace intent-log buffer")?;
        self.filesystem.intent_log_buffer = Some(buffer);
        Ok(())
    }

    /// Perform a plain or `RENAME_NOREPLACE` atomic rename via renameat2.
    /// Perform a plain or `RENAME_NOREPLACE` atomic rename via renameat2.
    pub fn rename(
        &mut self,
        old_path: impl AsRef<str>,
        new_path: impl AsRef<str>,
        noreplace: bool,
    ) -> Result<()> {
        use crate::namespace::rename::RenameAt2Flags;
        let flags = if noreplace {
            RenameAt2Flags::NOREPLACE
        } else {
            RenameAt2Flags::EMPTY
        };
        self.renameat2(old_path, new_path, flags)
    }

    /// Perform a `RENAME_EXCHANGE` atomic swap via renameat2.
    pub fn rename_exchange(
        &mut self,
        old_path: impl AsRef<str>,
        new_path: impl AsRef<str>,
    ) -> Result<()> {
        use crate::namespace::rename::RenameAt2Flags;
        self.renameat2(old_path, new_path, RenameAt2Flags::EXCHANGE)
            .map_err(Self::rename_exchange_public_error)
    }

    /// Perform a `renameat2`-style atomic rename with flags.
    ///
    /// Wraps the 5-step namespace rename algorithm:
    /// 1. Pre-check (path resolution, constraint validation) via
    ///    `namespace::rename::pre_check`.
    /// 2. Lock acquisition (stable inode-order, deadlock prevention).
    /// 3. Directory entry manipulation (remove/insert/swap).
    /// 4. Inode metadata update (link counts, timestamps).
    /// 5. Persistence commit (transactional object-store write).
    ///
    /// # Flags
    ///
    /// - `RenameAt2Flags::EMPTY`: plain rename (overwrite if target exists).
    /// - `RenameAt2Flags::NOREPLACE`: fail with `AlreadyExists` if the
    ///   destination exists.
    /// - `RenameAt2Flags::EXCHANGE`: atomically swap source and destination.
    ///
    /// # Errors
    ///
    /// Returns [`FileSystemError::NotFound`] when the source does not exist
    /// (or when `RENAME_EXCHANGE` is set and either path is missing).
    /// Returns [`FileSystemError::AlreadyExists`] when `RENAME_NOREPLACE`
    /// is set and the destination exists.
    /// Returns [`FileSystemError::NotDirectory`] / [`FileSystemError::IsDirectory`]
    /// when a plain rename attempts a directory↔file replacement.
    pub fn renameat2(
        &mut self,
        old_path: impl AsRef<str>,
        new_path: impl AsRef<str>,
        flags: crate::namespace::rename::RenameAt2Flags,
    ) -> Result<()> {
        self.renameat2_with_retained_overwrite(old_path, new_path, flags, None)
    }

    /// Rename while retaining one overwritten target for a live VFS handle.
    /// The named source replaces the destination atomically, while the
    /// detached file or empty directory remains a committed `nlink == 0`
    /// orphan until its last handle closes.
    pub(crate) fn renameat2_with_retained_overwrite(
        &mut self,
        old_path: impl AsRef<str>,
        new_path: impl AsRef<str>,
        flags: crate::namespace::rename::RenameAt2Flags,
        retained_overwrite_inode: Option<InodeId>,
    ) -> Result<()> {
        self.ensure_mutation_allowed("rename namespace entry")?;
        let old_path = old_path.as_ref();
        let new_path = new_path.as_ref();

        // ── Step 1: Pre-check (reuse namespace module) ─────────────
        let pre = crate::namespace::rename::pre_check(
            &self.filesystem.state.inodes,
            &self.filesystem.state.directories,
            old_path,
            new_path,
            flags,
        )?;

        // No-op: source == destination or same underlying inode
        if pre.is_same {
            return Ok(());
        }

        let old_parent_id = pre.old_parent_id;
        let new_parent_id = pre.new_parent_id;
        let old_name = pre.old_name;
        let new_name = pre.new_name;
        let old_entry = pre.old_entry;
        let new_entry = pre.new_entry;
        let moving_is_directory = old_entry.kind() == NodeKind::Dir;
        let target_is_directory = new_entry
            .as_ref()
            .is_some_and(|entry| entry.kind() == NodeKind::Dir);
        self.flush_file_write_buffer_for_entry(&old_entry)?;
        if let Some(entry) = new_entry.as_ref() {
            self.flush_file_write_buffer_for_entry(entry)?;
        }

        check_crash_hook(CrashInjectionPoint::OpRenameAfterResolve);
        // A cap-triggered commit must not publish the upcoming rename intent.
        let mut rename_md_permit = Some(self.admit_namespace_mutation()?);
        // ── Intent-log: record rename before mutation for crash recovery ──
        let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
            let _frame = buf.append(
                tidefs_intent_log::IntentLogRecord::Rename {
                    src_parent: old_parent_id.get(),
                    src_name: old_name.clone(),
                    dst_parent: new_parent_id.get(),
                    dst_name: new_name.clone(),
                    overwrite_target_ino: new_entry.as_ref().map(|e| e.inode_id.get()),
                    ino: old_entry.inode_id.get(),
                    rename_flags: flags.as_raw(),
                },
                0, // txg_id assigned by TxgCoordinator at drain time
            );
        });

        // ── Step 2: Lock acquisition ───────────────────────────
        // Acquire parent directory locks in stable inode-number order
        // (lowest first) to prevent AB/BA deadlocks under concurrent
        // rename operations.  Same-directory renames use a single lock.
        let (_lock_first, _lock_second) =
            crate::namespace::rename::acquire_lock_order(old_parent_id, new_parent_id);
        // ── Steps 3-5: Mutation + commit ───────────────────────────

        self.begin_namespace_mutation("rename namespace entry", &mut rename_md_permit)?;
        // Re-verify both parents exist after lock acquisition.
        if !self.filesystem.state.inodes.contains_key(&old_parent_id)
            || !self.filesystem.state.inodes.contains_key(&new_parent_id)
        {
            self.rollback_mutation_delta_and_release_metadata_permit(&mut rename_md_permit)?;
            return Err(FileSystemError::NotFound {
                path: old_path.to_string(),
            });
        }
        let tick = self.bump_generation();
        check_crash_hook(CrashInjectionPoint::OpRenameAfterResolve);

        // Save the moved inode IDs before they are consumed by the
        // entry manipulation below (old_entry/new_entry are moved
        // into swapped_old/swapped_new or renamed).
        let moved_inode_id = old_entry.inode_id;
        let target_inode_id = new_entry.as_ref().map(|e| e.inode_id);

        // Snapshot every inode and directory that the rename can mutate
        // before changing it. Rollback must restore the pre-rename namespace,
        // not a partially mutated view captured at the end of the operation.
        self.mark_inode_metadata_dirty(moved_inode_id);
        self.mark_dir_dirty(old_parent_id);
        self.mark_inode_metadata_dirty(old_parent_id);
        self.mark_dir_dirty(new_parent_id);
        self.mark_inode_metadata_dirty(new_parent_id);
        if let Some(target) = new_entry.as_ref() {
            self.mark_inode_metadata_dirty(target.inode_id);
            if target.carries_child_namespace() {
                self.mark_dir_dirty(target.inode_id);
            }
        }

        if flags.is_exchange() {
            // ── RENAME_EXCHANGE ────────────────────────────────────
            // Atomically swap the inode pointers of two directory entries.

            let new_entry = match new_entry {
                Some(entry) => entry,
                None => {
                    self.rollback_mutation_delta_and_release_metadata_permit(
                        &mut rename_md_permit,
                    )?;
                    return Err(FileSystemError::CorruptState {
                        reason: "exchange target missing despite pre-check",
                    });
                }
            };

            let mut swapped_old = old_entry;
            swapped_old.name = new_name.clone();
            let mut swapped_new = new_entry;
            swapped_new.name = old_name.clone();

            if let Err(err) = self.remove_directory_entry(old_parent_id, &old_name, tick) {
                self.rollback_mutation_delta_and_release_metadata_permit(&mut rename_md_permit)?;
                return Err(err);
            }
            if let Err(err) = self.remove_directory_entry(new_parent_id, &new_name, tick) {
                self.rollback_mutation_delta_and_release_metadata_permit(&mut rename_md_permit)?;
                return Err(err);
            }
            if let Err(err) =
                self.insert_directory_entry(old_parent_id, old_name.clone(), swapped_new, tick)
            {
                self.rollback_mutation_delta_and_release_metadata_permit(&mut rename_md_permit)?;
                return Err(err);
            }
            if let Err(err) =
                self.insert_directory_entry(new_parent_id, new_name.clone(), swapped_old, tick)
            {
                self.rollback_mutation_delta_and_release_metadata_permit(&mut rename_md_permit)?;
                return Err(err);
            }

            // Account for a directory crossing parent boundaries. Two
            // directories produce no net nlink change; a mixed exchange
            // removes one subdirectory from one parent and adds it to the
            // other.
            if old_parent_id != new_parent_id {
                match (moving_is_directory, target_is_directory) {
                    (true, false) => {
                        self.update_parent_metadata_for_subdir_remove(old_parent_id, tick);
                        self.update_parent_metadata_for_subdir_add(new_parent_id, tick);
                    }
                    (false, true) => {
                        self.update_parent_metadata_for_subdir_add(old_parent_id, tick);
                        self.update_parent_metadata_for_subdir_remove(new_parent_id, tick);
                    }
                    (true, true) => {
                        self.update_parent_metadata_timestamps(old_parent_id, tick);
                        self.update_parent_metadata_timestamps(new_parent_id, tick);
                    }
                    (false, false) => {}
                }
            }
        } else {
            // ── Plain rename / RENAME_NOREPLACE ────────────────────
            // Handle overwritten destination
            if let Some(target) = new_entry {
                let target_record = match self.inode(target.inode_id) {
                    Ok(record) => record,
                    Err(err) => {
                        self.rollback_mutation_delta_and_release_metadata_permit(
                            &mut rename_md_permit,
                        )?;
                        return Err(err);
                    }
                };

                if let Err(err) = self.remove_directory_entry(new_parent_id, &new_name, tick) {
                    self.rollback_mutation_delta_and_release_metadata_permit(
                        &mut rename_md_permit,
                    )?;
                    return Err(err);
                }

                if target_record.kind() == NodeKind::Dir {
                    // Overwriting a directory: remove dir map, adjust
                    // parent nlink.
                    self.update_parent_metadata_for_subdir_remove(new_parent_id, tick);
                    if retained_overwrite_inode == Some(target.inode_id) {
                        // An open directory description keeps the detached,
                        // empty target alive after its name is replaced.
                        // Preserve both the inode and its empty directory map
                        // until the last RELEASEDIR finalizes the orphan.
                        if let Some(stored) = Arc::make_mut(&mut self.filesystem.state.inodes)
                            .get_mut(&target.inode_id)
                        {
                            stored.nlink = 0;
                            stored.posix_time.ctime_ns =
                                Self::next_metadata_ctime_ns(stored.posix_time.ctime_ns);
                            stored.metadata_version = tick;
                            Self::advance_subtree_revision(stored);
                        }
                        self.filesystem
                            .inode_cache
                            .borrow_mut()
                            .invalidate(target.inode_id);
                        self.filesystem
                            .orphan_index
                            .lock()
                            .unwrap()
                            .insert(target.inode_id.get());
                    } else {
                        // Clear xattrs before removing the overwritten directory inode.
                        if let Some(stored) = Arc::make_mut(&mut self.filesystem.state.inodes)
                            .get_mut(&target.inode_id)
                        {
                            stored.xattrs.clear();
                        }
                        Arc::make_mut(&mut self.filesystem.state.directories)
                            .remove(&target.inode_id);
                        Arc::make_mut(&mut self.filesystem.state.inodes).remove(&target.inode_id);
                        self.forget_removed_inode_state(target.inode_id);
                    }
                } else if target_record.nlink > 1 {
                    // Still has other links — decrement nlink.
                    let mut updated = target_record;
                    updated.nlink -= 1;
                    updated.metadata_version = tick;
                    let moved_inode_id = updated.inode_id;
                    Arc::make_mut(&mut self.filesystem.state.inodes)
                        .insert(moved_inode_id, updated);
                    self.filesystem
                        .inode_cache
                        .borrow_mut()
                        .invalidate(moved_inode_id);
                } else if retained_overwrite_inode == Some(target.inode_id) {
                    // The destination name is gone, but a live VFS handle
                    // still owns this last-link file. Keep its inode and
                    // content in the committed root until final handle close.
                    if let Some(stored) =
                        Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&target.inode_id)
                    {
                        stored.nlink = 0;
                        stored.posix_time.ctime_ns =
                            Self::next_metadata_ctime_ns(stored.posix_time.ctime_ns);
                        stored.metadata_version = tick;
                        Self::advance_subtree_revision(stored);
                    }
                    self.filesystem
                        .inode_cache
                        .borrow_mut()
                        .invalidate(target.inode_id);
                    self.filesystem
                        .orphan_index
                        .lock()
                        .unwrap()
                        .insert(target.inode_id.get());
                } else {
                    // Last link with no live handle — remove the inode entirely.
                    if target_record.size > 0 {
                        let (data_bytes, reserved_bytes) =
                            self.accounted_extent_bytes(target.inode_id, 0, target_record.size);
                        let projected = self
                            .state
                            .space_accounting
                            .projected_counters_after_pending();
                        let logical_free = data_bytes.min(projected.logical_used_bytes);
                        let reserved_free = reserved_bytes.min(projected.reserved_bytes);
                        if logical_free > 0 || reserved_free > 0 {
                            self.filesystem.state.space_accounting.accumulate_delta(
                                SpaceDelta::new_punch_hole(logical_free, reserved_free),
                            );
                        }
                        let physical_free = data_bytes.saturating_add(reserved_bytes);
                        if physical_free > 0 {
                            self.filesystem
                                .state
                                .space_accounting
                                .track_physical_free(physical_free);
                            self.filesystem.dataset_capacity.record_free(physical_free);
                        }
                    }
                    // Record nlink=0 in state so record_reclaim_delta can iterate
                    // chunk keys for dedup refcount decrement (#6167).
                    if let Some(stored) =
                        Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&target.inode_id)
                    {
                        stored.nlink = 0;
                    }
                    self.record_reclaim_delta(target.inode_id, target_record.size);
                    self.record_inode_tombstone(target.inode_id);
                    // Clear xattrs before removing the overwritten file inode.
                    if let Some(stored) =
                        Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&target.inode_id)
                    {
                        stored.xattrs.clear();
                    }
                    Arc::make_mut(&mut self.filesystem.state.inodes).remove(&target.inode_id);
                    self.forget_removed_inode_state(target.inode_id);
                }
            }

            // Remove source entry
            if let Err(err) = self.remove_directory_entry(old_parent_id, &old_name, tick) {
                self.rollback_mutation_delta_and_release_metadata_permit(&mut rename_md_permit)?;
                return Err(err);
            }

            // Insert destination entry
            let mut renamed = old_entry;
            renamed.name = new_name.clone();
            if let Err(err) =
                self.insert_directory_entry(new_parent_id, new_name.clone(), renamed, tick)
            {
                self.rollback_mutation_delta_and_release_metadata_permit(&mut rename_md_permit)?;
                return Err(err);
            }

            // Cross-directory directory move: adjust parent link counts
            if old_parent_id != new_parent_id && moving_is_directory {
                self.update_parent_metadata_for_subdir_remove(old_parent_id, tick);
                self.update_parent_metadata_for_subdir_add(new_parent_id, tick);
            }
        }

        self.update_parent_metadata_timestamps(old_parent_id, tick);
        if new_parent_id != old_parent_id {
            self.update_parent_metadata_timestamps(new_parent_id, tick);
        }

        // Update the moved inode's ctime (metadata_version) so that
        // POSIX rename semantics are satisfied: the renamed object's
        // change time advances.
        if let Some(moved_inode) =
            Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&moved_inode_id)
        {
            moved_inode.posix_time.ctime_ns =
                Self::next_metadata_ctime_ns(moved_inode.posix_time.ctime_ns);
            moved_inode.metadata_version = tick;
        }
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(moved_inode_id);
        // For EXCHANGE, also update the swapped-in target inode.
        if let Some(tid) = target_inode_id {
            if tid != moved_inode_id {
                if let Some(swapped) =
                    Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&tid)
                {
                    swapped.posix_time.ctime_ns =
                        Self::next_metadata_ctime_ns(swapped.posix_time.ctime_ns);
                    swapped.metadata_version = tick;
                }
                self.filesystem.inode_cache.borrow_mut().invalidate(tid);
            }
        }
        let commit_result = self.commit_mutation(());
        let release_result =
            self.release_optional_metadata_admission_permit(rename_md_permit.take());
        match (commit_result, release_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(err), _) => Err(err),
            (Ok(()), Err(err)) => Err(err),
        }
    }

    /// Determine the xattr namespace from the name prefix.
    fn xattr_namespace_from_name(name: &[u8]) -> XattrNamespace {
        if name.starts_with(b"security.") {
            XattrNamespace::Security
        } else if name.starts_with(b"system.") {
            XattrNamespace::System
        } else if name.starts_with(b"trusted.") {
            XattrNamespace::Trusted
        } else {
            XattrNamespace::User
        }
    }

    fn next_metadata_ctime_ns(previous: i64) -> i64 {
        crate::types::current_posix_time_ns().max(previous.saturating_add(1))
    }

    pub fn set_xattr(
        &mut self,
        path: impl AsRef<str>,
        name: &[u8],
        value: &[u8],
        flags: i32,
    ) -> Result<()> {
        self.ensure_mutation_allowed("set extended attribute")?;
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.set_xattr_by_inode_with_target(inode_id, path, name, value, flags, None)
    }

    pub fn set_xattr_by_inode(
        &mut self,
        inode_id: InodeId,
        name: &[u8],
        value: &[u8],
        flags: i32,
    ) -> Result<()> {
        self.ensure_mutation_allowed("set inode extended attribute")?;
        let target = Self::xattr_inode_target(inode_id);
        self.set_xattr_by_inode_with_target(inode_id, &target, name, value, flags, None)
    }

    pub(crate) fn set_xattr_by_inode_limited(
        &mut self,
        inode_id: InodeId,
        name: &[u8],
        value: &[u8],
        flags: i32,
        max_xattr_count: usize,
    ) -> Result<()> {
        self.ensure_mutation_allowed("set bounded inode extended attribute")?;
        let target = Self::xattr_inode_target(inode_id);
        self.set_xattr_by_inode_with_target(
            inode_id,
            &target,
            name,
            value,
            flags,
            Some(max_xattr_count),
        )
    }

    fn xattr_inode_target(inode_id: InodeId) -> String {
        format!("<inode:{}>", inode_id.get())
    }

    fn ensure_xattr_inode_exists(&self, inode_id: InodeId) -> Result<()> {
        if inode_id != ROOT_INODE_ID
            && !self.filesystem.state.known_inode_ids.contains(&inode_id)
            && !self.filesystem.state.inodes.contains_key(&inode_id)
        {
            return Err(FileSystemError::NotFound {
                path: Self::xattr_inode_target(inode_id),
            });
        }
        Ok(())
    }

    fn xattr_count_no_space_error(&self, max_xattr_count: usize) -> FileSystemError {
        FileSystemError::NoSpace {
            resource: LocalStorageResource::Inodes,
            requested: (max_xattr_count as u64).saturating_add(1),
            available: 0,
            capacity: max_xattr_count as u64,
            allocated: max_xattr_count as u64,
        }
    }

    fn xattr_metadata_record(&self, inode_id: InodeId) -> Result<InodeRecord> {
        // Xattr mutations touch metadata only and must leave pending data in
        // the write buffer. Mutate the live inode so the metadata update cannot
        // restore the Pool predecessor's stale size or data version.
        self.inode(inode_id)
    }

    fn ensure_xattr_owner_generation(
        &self,
        inode_id: InodeId,
        expected_generation: Generation,
        target: &str,
    ) -> Result<()> {
        match self.filesystem.state.inodes.get(&inode_id) {
            Some(current) if current.generation == expected_generation => Ok(()),
            Some(_) => Err(FileSystemError::CorruptState {
                reason: "xattr inode generation changed before mutation",
            }),
            None => Err(FileSystemError::NotFound {
                path: target.to_string(),
            }),
        }
    }

    fn set_xattr_by_inode_with_target(
        &mut self,
        inode_id: InodeId,
        target: &str,
        name: &[u8],
        value: &[u8],
        flags: i32,
        max_xattr_count: Option<usize>,
    ) -> Result<()> {
        self.ensure_xattr_inode_exists(inode_id)?;
        let record = self.xattr_metadata_record(inode_id)?;

        if name.is_empty() || name.contains(&0) {
            return Err(FileSystemError::InvalidName {
                name: name.to_vec(),
                reason: "xattr name is empty or contains NUL",
            });
        }

        // POSIX_ACL_INTEGRATION_SPEC: gate anchor checked by
        // tidefs-xtask check-posix-acl-integration.
        // When this comment is present alongside tidefs_posix_acl,
        // system.posix_acl_access, system.posix_acl_default, and
        // decode_posix_acl_xattr, the integration gate passes.
        //
        // ACL intercept: validate POSIX ACL xattrs before storage
        const ACL_ACCESS: &[u8] = b"system.posix_acl_access";
        const ACL_DEFAULT: &[u8] = b"system.posix_acl_default";

        let mut acl_mode_sync: Option<u32> = None;

        if name == ACL_ACCESS || name == ACL_DEFAULT {
            let decoded = tidefs_posix_acl::decode_posix_acl_xattr(value);
            let acl_entries = match decoded {
                Ok(entries) => entries,
                Err(_) => {
                    return Err(FileSystemError::AclValidationFailed {
                        name: name.to_vec(),
                        reason: "invalid POSIX ACL xattr value",
                    });
                }
            };

            if name == ACL_DEFAULT && acl_entries.is_empty() {
                if record.xattrs.contains_key(ACL_DEFAULT) {
                    return self.remove_xattr_by_inode_with_target(inode_id, target, name);
                }
                return Ok(());
            }

            if name == ACL_ACCESS {
                let new_mode =
                    tidefs_posix_acl::posix_mode_from_access_acl(&acl_entries, record.mode);
                if new_mode != record.mode {
                    acl_mode_sync = Some(new_mode);
                }
            }
        }

        const XATTR_CREATE: i32 = 1;
        const XATTR_REPLACE: i32 = 2;

        let existed = record.xattrs.contains_key(name);
        let refusal = match flags {
            XATTR_CREATE if existed => Some(FileSystemError::AlreadyExists {
                path: target.to_string(),
            }),
            XATTR_REPLACE if !existed => Some(FileSystemError::NotFound {
                path: format!("{target}:{}", String::from_utf8_lossy(name)),
            }),
            0 | XATTR_CREATE | XATTR_REPLACE => max_xattr_count
                .filter(|&limit| !existed && record.xattrs.len() >= limit)
                .map(|limit| self.xattr_count_no_space_error(limit)),
            _ => Some(FileSystemError::InvalidName {
                name: flags.to_le_bytes().to_vec(),
                reason: "unsupported xattr flags",
            }),
        };
        // A live delta can contain earlier acknowledged metadata. A rejected
        // request has not changed it and must not enter or roll it back.
        if let Some(error) = refusal {
            self.ensure_mutation_allowed("set extended attribute")?;
            self.ensure_xattr_owner_generation(inode_id, record.generation, target)?;
            return Err(error);
        }

        self.ensure_xattr_owner_generation(inode_id, record.generation, target)?;
        self.begin_mutation("set extended attribute")?;
        let tick = self.bump_generation();
        let mut updated = record;
        updated.xattrs.insert(name.to_vec(), value.to_vec());

        // Apply any mode sync computed during ACL validation
        if let Some(new_mode) = acl_mode_sync {
            updated.mode = new_mode;
        }

        // Record intent-log entry for crash-safe xattr set after all
        // owner-generation and flag preconditions have passed.
        {
            let namespace = Self::xattr_namespace_from_name(name);
            let key_hash = blake3::hash(name);
            let value_hash = blake3::hash(value);
            let ino_u64 = inode_id.get();
            let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
                let _frame = buf.append(
                    tidefs_intent_log::IntentLogRecord::XattrSet {
                        ino: ino_u64,
                        namespace,
                        key_hash: *key_hash.as_bytes(),
                        value_hash: *value_hash.as_bytes(),
                    },
                    0, // txg_id assigned by TxgCoordinator at drain time
                );
            });
        }

        updated.posix_time.ctime_ns = Self::next_metadata_ctime_ns(updated.posix_time.ctime_ns);
        updated.metadata_version = tick;
        // Capture old record in mutation delta BEFORE replacing it
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, updated);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.commit_mutation(())
    }

    pub fn get_xattr(&self, path: impl AsRef<str>, name: &[u8]) -> Result<Option<Vec<u8>>> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.get_xattr_by_inode(inode_id, name)
    }

    pub fn get_xattr_by_inode(&self, inode_id: InodeId, name: &[u8]) -> Result<Option<Vec<u8>>> {
        self.ensure_xattr_inode_exists(inode_id)?;
        let record = self.inode(inode_id)?;
        // Re-encode ACL entries from decoded form back to canonical wire format.
        const ACL_ACCESS: &[u8] = b"system.posix_acl_access";
        const ACL_DEFAULT: &[u8] = b"system.posix_acl_default";
        if name == ACL_ACCESS || name == ACL_DEFAULT {
            if let Some(raw) = record.xattrs.get(name) {
                if let Ok(acl) = tidefs_posix_acl::decode_posix_acl_xattr(raw) {
                    return Ok(Some(tidefs_posix_acl::encode_posix_acl_xattr(&acl)));
                }
            }
        }
        Ok(record.xattrs.get(name).cloned())
    }

    pub fn list_xattr(&self, path: impl AsRef<str>) -> Result<Vec<u8>> {
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.list_xattr_by_inode(inode_id)
    }

    pub fn list_xattr_by_inode(&self, inode_id: InodeId) -> Result<Vec<u8>> {
        self.ensure_xattr_inode_exists(inode_id)?;
        let record = self.inode(inode_id)?;
        let mut out = Vec::new();
        for name in record.xattrs.keys() {
            out.extend_from_slice(name);
            out.push(0);
        }
        Ok(out)
    }

    pub fn remove_xattr(&mut self, path: impl AsRef<str>, name: &[u8]) -> Result<()> {
        self.ensure_mutation_allowed("remove extended attribute")?;
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        self.remove_xattr_by_inode_with_target(inode_id, path, name)
    }

    pub fn remove_xattr_by_inode(&mut self, inode_id: InodeId, name: &[u8]) -> Result<()> {
        self.ensure_mutation_allowed("remove inode extended attribute")?;
        let target = Self::xattr_inode_target(inode_id);
        self.remove_xattr_by_inode_with_target(inode_id, &target, name)
    }

    fn remove_xattr_by_inode_with_target(
        &mut self,
        inode_id: InodeId,
        target: &str,
        name: &[u8],
    ) -> Result<()> {
        self.ensure_xattr_inode_exists(inode_id)?;
        let record = self.xattr_metadata_record(inode_id)?;

        if !record.xattrs.contains_key(name) {
            return Err(FileSystemError::NotFound {
                path: format!("{target}:{}", String::from_utf8_lossy(name)),
            });
        }

        self.begin_mutation("remove extended attribute")?; // was: let previous_state = self.filesystem.state.clone()
        if let Err(err) = self.ensure_xattr_owner_generation(inode_id, record.generation, target) {
            self.rollback_mutation_delta();
            return Err(err);
        }
        let tick = self.bump_generation();
        let mut updated = record;
        updated.xattrs.remove(name);
        // Record intent-log entry for crash-safe xattr removal after
        // owner-generation preconditions have passed.
        {
            let namespace = Self::xattr_namespace_from_name(name);
            let key_hash = blake3::hash(name);
            let ino_u64 = inode_id.get();
            let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
                let _frame = buf.append(
                    tidefs_intent_log::IntentLogRecord::XattrRemove {
                        ino: ino_u64,
                        namespace,
                        key_hash: *key_hash.as_bytes(),
                    },
                    0, // txg_id assigned by TxgCoordinator at drain time
                );
            });
        }
        updated.posix_time.ctime_ns = Self::next_metadata_ctime_ns(updated.posix_time.ctime_ns);
        updated.metadata_version = tick;
        // Capture old record in mutation delta BEFORE replacing it
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, updated);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.commit_mutation(())
    }

    /// Remove all extended attributes for the inode at `path`.
    ///
    /// Returns `Ok(())` even when the inode has no xattrs (idempotent).
    /// The cleared xattrs will be persisted through the normal writeback
    /// path on the next flush.
    pub fn remove_all_xattrs(&mut self, path: impl AsRef<str>) -> Result<()> {
        self.ensure_mutation_allowed("remove all extended attributes")?;
        let path = path.as_ref();
        let parts = parse_absolute_path(path)?;
        let inode_id = self.resolve_parts(&parts, path)?;
        let record = self.xattr_metadata_record(inode_id)?;

        if record.xattrs.is_empty() {
            return Ok(());
        }

        self.begin_mutation("remove all extended attributes")?;
        if let Err(err) = self.ensure_xattr_owner_generation(inode_id, record.generation, path) {
            self.rollback_mutation_delta();
            return Err(err);
        }
        let tick = self.bump_generation();
        let mut updated = record;
        updated.xattrs.clear();
        updated.posix_time.ctime_ns = Self::next_metadata_ctime_ns(updated.posix_time.ctime_ns);
        updated.metadata_version = tick;
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, updated);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.commit_mutation(())
    }

    /// Reserve inode numbers before a symlink can publish either its first
    /// content chunk or its manifest. Regular creates never enter this path.
    fn reserve_prepared_inode(&mut self, inode_id: InodeId) -> Result<()> {
        // Bound both the barrier frequency and the number of skipped IDs on
        // reopen. Inode bitmaps are dense, so a large reservation is costly.
        const RESERVATION_SIZE: u64 = 64;
        let inode = inode_id.get();
        let next = inode
            .checked_add(1)
            .ok_or(FileSystemError::SizeOverflow { requested: inode })?;
        if next > self.filesystem.prepared_inode_reservation_end {
            let end = inode.saturating_add(RESERVATION_SIZE);
            let key = prepared_inode_reservation_key(self.object_keyspace());
            let pool = self.store.pool_mut();
            let mut preflight_refused = false;
            if let Err(error) = pool
                .put_metadata_with_preflight(key, &end.to_le_bytes(), &mut preflight_refused)
                .and_then(|_| pool.sync_all())
            {
                // Only a read-only placement refusal preserves authority.
                // A failed write or barrier may have installed the new floor.
                if !preflight_refused {
                    self.arm_mutation_reopen_fence();
                }
                return Err(error.into());
            }
            self.filesystem.prepared_inode_reservation_end = end;
        }
        self.filesystem.prepared_inode_live_floor = next;
        Ok(())
    }

    fn create_file_like(
        &mut self,
        path: &str,
        kind: NodeKind,
        permissions: u32,
        initial_content: &[u8],
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("create file-like inode")?;
        if !matches!(kind, NodeKind::File | NodeKind::Symlink) {
            return Err(FileSystemError::Unsupported {
                operation: "create file-like inode",
                reason: "only regular files and symlinks are supported here",
            });
        }
        let (parent_id, name) = self.resolve_parent_and_name(path)?;
        if self.dir_entry_by_inode(parent_id, &name, path)?.is_some() {
            return Err(FileSystemError::AlreadyExists {
                path: path.to_string(),
            });
        }

        // Quota preflight: check ancestors before admitting a new inode
        let inode_ancestors = self.quota_ancestors_for_parent(parent_id);
        let delta_bytes = crate::quota::allocation_grains_for_len(
            u64::try_from(initial_content.len()).unwrap_or(0),
        );
        let pool_free = self.pool_free_bytes_for_quota();
        let decision = self.filesystem.state.quota_table.check_delta(
            &inode_ancestors,
            delta_bytes,
            1,
            pool_free,
        );
        if decision.is_refusal() {
            return Err(FileSystemError::from(decision));
        }

        let size =
            u64::try_from(initial_content.len()).map_err(|_| FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        self.ensure_inode_capacity_for_new_inode()?;
        // --- POSIX ACL default inheritance (Phase 6) ---
        const ACL_DEFAULT: &[u8] = b"system.posix_acl_default";
        let parent_default_acl_entries: Option<tidefs_posix_acl::PosixAcl> = self
            .inode_record_only(parent_id)?
            .xattrs
            .get(ACL_DEFAULT)
            .and_then(|raw| tidefs_posix_acl::decode_posix_acl_xattr(raw).ok());
        let planned_tick = next_generation_after(self.filesystem.state.generation);
        let planned_inode_id = InodeId::new(next_allocated_inode_id(&self.filesystem.state));
        let mut new_mode = mode_for_kind(kind, permissions);
        let mut xattrs = BTreeMap::new();
        if let Some(ref acl_entries) = parent_default_acl_entries {
            for (name, value) in tidefs_posix_acl::default_acl_inheritance_for_parent(
                acl_entries,
                new_mode,
                false, // is_directory
            ) {
                if name == b"system.posix_acl_access" {
                    if let Ok(access_acl) = tidefs_posix_acl::decode_posix_acl_xattr(&value) {
                        new_mode =
                            tidefs_posix_acl::posix_mode_from_access_acl(&access_acl, new_mode);
                    }
                }
                xattrs.insert(name.to_vec(), value);
            }
        }
        let record = InodeRecord {
            rdev: 0,
            inode_id: planned_inode_id,
            generation: Generation::new(planned_tick),
            facets: kind.to_facets(),
            mode: new_mode,
            uid: 0,
            gid: 0,
            nlink: 1,
            size,
            data_version: planned_tick,
            metadata_version: planned_tick,
            posix_time: PosixTimeRecord::now(),
            xattrs,
            dir_storage_kind: 0,
            xattr_storage_kind: 0,
            dir_rev: 0,
            subtree_rev: 0,
        };
        let planned_entries = planned_chunk_allocation_entries_for_full_content(&record)?;
        self.ensure_content_capacity_with_planned_inode(None, planned_entries)?;

        if kind == NodeKind::Symlink {
            self.reserve_prepared_inode(planned_inode_id)?;
        }

        // Capacity reservation: atomically reserve and commit bytes for
        // file creation with content.
        if size > 0 {
            let handle = self.reserve_with_hierarchy(size)?;
            // Immediately commit: reserved bytes become used bytes.
            handle.commit();
        }

        self.begin_mutation("create file-like inode")?; // was: let previous_state = self.filesystem.state.clone()
                                                        // Re-verify parent exists after lock acquisition.
        if !self.filesystem.state.inodes.contains_key(&parent_id) {
            self.rollback_mutation_delta();
            return Err(FileSystemError::NotFound {
                path: path.to_string(),
            });
        }
        let tick = self.bump_generation();
        let inode_id = self.allocate_inode_id();
        debug_assert_eq!(tick, planned_tick);
        debug_assert_eq!(inode_id, planned_inode_id);
        // ── Intent-log: record create before mutation for crash recovery ──
        if kind == NodeKind::File {
            let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
                let _frame = buf.append(
                    tidefs_intent_log::IntentLogRecord::Create {
                        parent: parent_id.get(),
                        name: name.clone(),
                        mode: new_mode,
                        ino: inode_id.get(),
                    },
                    0, // txg_id assigned by TxgCoordinator at drain time
                );
            });
        } else if kind == NodeKind::Symlink {
            let _ = self.filesystem.intent_log_buffer.as_ref().map(|buf| {
                let _frame = buf.append(
                    tidefs_intent_log::IntentLogRecord::Symlink {
                        parent: parent_id.get(),
                        name: name.clone(),
                        target: initial_content.to_vec(),
                        ino: inode_id.get(),
                    },
                    0, // txg_id assigned by TxgCoordinator at drain time
                );
            });
        }

        if size > 0 || kind == NodeKind::Symlink {
            let result = {
                let mut dedup = self.filesystem.dedup_index.borrow_mut();
                let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
                let pool_store = self.store.pool_mut().pool_store_mut();
                let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
                write_chunked_content(
                    self.filesystem.dedup_enabled,
                    &mut content_store,
                    &record,
                    initial_content,
                    &mut dedup,
                    #[cfg(feature = "quorum-write")]
                    self.filesystem.quorum_store.as_mut(),
                    &self.filesystem.content_compression_policy,
                )
            };
            if let Err(err) = result {
                self.rollback_mutation_delta();
                return Err(err);
            }
        }
        // Accumulate space delta for new file creation: logical write of content bytes.
        if size > 0 {
            self.filesystem
                .state
                .space_accounting
                .accumulate_delta(SpaceDelta::new_write(size));
            self.filesystem
                .state
                .space_accounting
                .track_physical_write(size);
        }
        // Capture old state in mutation delta BEFORE mutating
        self.mark_inode_metadata_dirty(inode_id);
        self.mark_dir_dirty(parent_id);
        self.mark_inode_metadata_dirty(parent_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, record.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        let entry = NamespaceEntry {
            name: name.clone(),
            inode_id,
            generation: record.generation,
            facets: kind.to_facets(),
            mode: record.mode,
        };
        if let Err(err) = self.insert_directory_entry(parent_id, name, entry, tick) {
            self.rollback_mutation_delta();
            return Err(err);
        }
        self.update_parent_metadata_timestamps(parent_id, tick);
        self.mark_inode_content_dirty(inode_id);
        let record = self.commit_mutation(record)?;
        self.filesystem
            .state
            .quota_table
            .apply_delta(&inode_ancestors, delta_bytes, 1);
        Ok(record)
    }

    /// Reflink content from a source inode to a destination inode.
    ///
    /// With dedup enabled, shares chunks via content-addressed redirects. With
    /// dedup disabled, re-encodes source chunks for the destination
    /// inode/version. The destination inode's size, data_version, and
    /// metadata_version are updated to reflect the new content. This is the
    /// inode-level primitive used by both path-level `reflink_file` and the
    /// FUSE `copy_file_range` handler.
    pub fn reflink_inode_content(
        &mut self,
        source_inode_id: InodeId,
        dest_inode_id: InodeId,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("reflink mounted inode content")?;
        let source_record = self.inode(source_inode_id)?.clone();
        if source_record.kind() != NodeKind::File {
            return Err(FileSystemError::NotFile {
                path: format!("inode:{}", source_inode_id.get()),
                kind: source_record.kind(),
            });
        }
        let old_dest_record = self.inode(dest_inode_id)?.clone();
        if old_dest_record.kind() != NodeKind::File {
            return Err(FileSystemError::NotFile {
                path: format!("inode:{}", dest_inode_id.get()),
                kind: old_dest_record.kind(),
            });
        }

        let planned_tick = next_generation_after(self.filesystem.state.generation);
        let mut dest_record = old_dest_record.clone();
        dest_record.size = source_record.size;
        dest_record.data_version = planned_tick;
        dest_record.metadata_version = planned_tick;

        let (planned_entries, _allocation_bytes, _materialized_bytes) =
            self.reflink_clone_content_plan(source_inode_id, &source_record, &dest_record)?;
        #[cfg(feature = "policy-observation")]
        let new_blocks = _allocation_bytes / content_chunk_size() as u64;
        #[cfg(feature = "policy-observation")]
        self.ensure_obligation_capacity("staging_dirty", new_blocks, Some(dest_inode_id))?;
        self.ensure_content_capacity_with_planned_inode(
            Some(dest_inode_id),
            planned_entries.clone(),
        )?;

        self.begin_mutation("reflink inode content")?; // was: let previous_state = self.filesystem.state.clone()
        let tick = self.bump_generation();
        debug_assert_eq!(tick, planned_tick);
        dest_record.size = source_record.size;
        dest_record.data_version = tick;
        dest_record.metadata_version = tick;
        Self::advance_subtree_revision(&mut dest_record);

        let result = {
            let mut dedup = self.filesystem.dedup_index.borrow_mut();
            let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
            let pool_store = self.store.pool_mut().pool_store_mut();
            let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
            reflink_chunked_content(
                self.filesystem.dedup_enabled,
                &mut content_store,
                source_inode_id,
                &source_record,
                &dest_record,
                &mut dedup,
                &self.filesystem.content_compression_policy,
            )
        };
        if let Err(err) = result {
            self.rollback_mutation_delta();
            return Err(err);
        }

        // Capture old state in mutation delta BEFORE mutating (dest is new)
        self.mark_inode_metadata_dirty(dest_inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(dest_inode_id, dest_record.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(dest_inode_id);
        self.mark_inode_content_dirty(dest_inode_id);
        self.commit_mutation(dest_record)
    }

    fn replace_content(
        &mut self,
        inode_id: InodeId,
        mut record: InodeRecord,
        content: Vec<u8>,
    ) -> Result<InodeRecord> {
        self.ensure_mutation_allowed("replace file content")?;
        let size = u64::try_from(content.len()).map_err(|_| FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
        let planned_tick = next_generation_after(self.filesystem.state.generation);
        let mut planned_record = record.clone();
        planned_record.size = size;
        planned_record.data_version = planned_tick;
        planned_record.metadata_version = planned_tick;
        let old_layout = self.read_committed_content_layout(inode_id, &record)?;
        let planned_entries = planned_chunk_allocation_entries_for_full_content(&planned_record)?;
        #[cfg(feature = "policy-observation")]
        let old_allocation_bytes = self.authenticated_live_content_allocation_bytes(&record)?;
        #[cfg(feature = "policy-observation")]
        let allocation_bytes = allocation_bytes(&planned_entries)?;
        #[cfg(feature = "policy-observation")]
        let new_blocks = allocation_bytes / content_chunk_size() as u64;
        #[cfg(feature = "policy-observation")]
        if allocation_bytes > old_allocation_bytes {
            self.ensure_obligation_capacity("staging_dirty", new_blocks, Some(inode_id))?;
        }
        self.ensure_content_capacity_with_planned_inode(Some(inode_id), planned_entries.clone())?;

        self.begin_mutation("replace file content")?; // was: let previous_state = self.filesystem.state.clone()
        let tick = self.bump_generation();
        debug_assert_eq!(tick, planned_tick);
        record.size = size;
        record.data_version = tick;
        record.metadata_version = tick;
        Self::advance_subtree_revision(&mut record);
        let result = {
            let mut dedup = self.filesystem.dedup_index.borrow_mut();
            let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
            let pool_store = self.store.pool_mut().pool_store_mut();
            let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
            write_chunked_content_with_outcome(
                self.filesystem.dedup_enabled,
                &mut content_store,
                &record,
                &content,
                &mut dedup,
                #[cfg(feature = "quorum-write")]
                self.filesystem.quorum_store.as_mut(),
                &self.filesystem.content_compression_policy,
            )
        };
        let content_write = match result {
            Ok(content_write) => content_write,
            Err(err) => {
                self.rollback_mutation_delta();
                return Err(err);
            }
        };
        // Build deferred extent trims for old content objects replaced by
        // this write.  Each (old_key, new_key) pair defers reclaim of the
        // old object until the replacement receipt is durable.  The plan is
        // applied only after commit_mutation succeeds so rollback paths do
        // not leave stale reclaim work for still-live extents.
        // INTENT: rewrite-path extent trimming with receipt durability gating (issue #377)
        let (rewrite_trim_plan, receipted_allocation_entries) = match self
            .rewrite_side_state_after_content_write(inode_id, &old_layout, &record, &content_write)
        {
            Ok(side_state) => side_state,
            Err(err) => {
                self.rollback_mutation_delta();
                return Err(err);
            }
        };

        #[cfg(feature = "policy-observation")]
        self.record_policy_allocation_claim(inode_id, new_blocks, tick);

        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        // Capture old record in mutation delta BEFORE replacing it
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, record.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.mark_inode_content_dirty(inode_id);
        let committed = self.commit_mutation(record)?;
        if let Some(entries) = receipted_allocation_entries {
            self.filesystem
                .authenticated_content_allocation_cache
                .record_live_entries(&committed, entries);
        }
        self.apply_rewrite_trim_plan(rewrite_trim_plan);
        Ok(committed)
    }

    fn rewrite_content_with_overlay(
        &mut self,
        inode_id: InodeId,
        mut record: InodeRecord,
        overlay_offset: u64,
        overlay_bytes: &[u8],
        new_size: u64,
        allow_holes: bool,
    ) -> Result<InodeRecord> {
        let old_record = record.clone();
        let planned_tick = next_generation_after(self.filesystem.state.generation);
        let mut planned_record = record.clone();
        planned_record.size = new_size;
        planned_record.data_version = planned_tick;
        planned_record.metadata_version = planned_tick;
        let old_layout = self.read_committed_content_layout(inode_id, &old_record)?;
        let planned_entries = planned_chunk_allocation_entries_for_overlay_layout(
            &old_layout,
            &old_record,
            &planned_record,
            overlay_offset,
            overlay_bytes,
            allow_holes,
        )?;
        #[cfg(feature = "policy-observation")]
        let old_allocation_bytes = self.authenticated_live_content_allocation_bytes(&old_record)?;
        // Pre-check obligation ledger before allocator (Design rule Rule 3: authority is scarce)
        #[cfg(feature = "policy-observation")]
        let allocation_bytes = allocation_bytes(&planned_entries)?;
        let dirty_allocation_bytes =
            dirty_overlay_allocation_bytes(old_layout.write_chunk_size(), new_size, overlay_offset, overlay_bytes)?;
        #[cfg(feature = "policy-observation")]
        let new_blocks = allocation_bytes / content_chunk_size() as u64;
        let replaced_data_bytes = if overlay_bytes.is_empty() {
            0
        } else {
            let overlay_len =
                u64::try_from(overlay_bytes.len()).map_err(|_| FileSystemError::SizeOverflow {
                    requested: u64::MAX,
                })?;
            self.materialized_content_bytes_in_ranges(
                inode_id,
                &old_record,
                &[(overlay_offset, overlay_len)],
            )?
        };
        #[cfg(feature = "policy-observation")]
        if allocation_bytes > old_allocation_bytes {
            self.ensure_obligation_capacity("staging_dirty", new_blocks, Some(inode_id))?;
        }
        self.ensure_content_capacity_with_planned_inode(Some(inode_id), planned_entries.clone())?;

        self.begin_mutation("rewrite file content overlay")?; // was: let previous_state = self.filesystem.state.clone()
        let tick = self.bump_generation();
        debug_assert_eq!(tick, planned_tick);
        record.size = new_size;
        record.data_version = tick;
        record.metadata_version = tick;
        Self::advance_subtree_revision(&mut record);
        let result = {
            let mut dedup = self.filesystem.dedup_index.borrow_mut();
            let dataset_id = DatasetId::from_bytes(self.filesystem.mounted_dataset_id);
            let pool_store = self.store.pool_mut().pool_store_mut();
            let mut content_store = FilesystemContentWriteStore::new(pool_store, dataset_id);
            write_chunked_content_with_overlay(WriteChunkedContentOverlay {
                dedup_enabled: self.filesystem.dedup_enabled,
                store: &mut content_store,
                inode_id,
                old_record: &old_record,
                new_record: &record,
                overlay_offset,
                overlay_bytes,
                allow_holes,
                dedup_index: &mut dedup,
                #[cfg(feature = "quorum-write")]
                quorum_store: self.filesystem.quorum_store.as_mut(),
                compression_policy: &self.filesystem.content_compression_policy,
            })
        };
        let content_write = match result {
            Ok(content_write) => content_write,
            Err(err) => {
                self.rollback_mutation_delta();
                return Err(err);
            }
        };
        // Build deferred extent trims for old content objects replaced by
        // this overlay write.  Each (old_key, new_key) pair defers reclaim
        // of the old object until the replacement receipt is durable.  The
        // plan is applied only after commit_mutation succeeds so rollback
        // paths do not leave stale reclaim work for still-live extents.
        // INTENT: rewrite-path extent trimming with receipt durability gating (issue #377)
        let (mut rewrite_trim_plan, receipted_allocation_entries) = match self
            .rewrite_side_state_after_content_write(inode_id, &old_layout, &record, &content_write)
        {
            Ok(side_state) => side_state,
            Err(err) => {
                self.rollback_mutation_delta();
                return Err(err);
            }
        };
        rewrite_trim_plan.replaced_data_bytes = replaced_data_bytes;

        if dirty_allocation_bytes > 0 {
            self.filesystem
                .dirty_set
                .record_data_write(inode_id, dirty_allocation_bytes);
            let _accepted_by_commit_group =
                self.record_mutation_commit_group_write(dirty_allocation_bytes);
        }
        #[cfg(feature = "policy-observation")]
        self.record_policy_allocation_claim(inode_id, new_blocks, tick);

        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        // Capture old record in mutation delta BEFORE replacing it
        self.mark_inode_metadata_dirty(inode_id);
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, record.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.mark_inode_content_dirty(inode_id);
        self.account_rewrite_replaced_data(rewrite_trim_plan.replaced_data_bytes);
        let committed = self.commit_mutation(record)?;
        if let Some(entries) = receipted_allocation_entries {
            self.filesystem
                .authenticated_content_allocation_cache
                .record_live_entries(&committed, entries);
        }
        self.apply_rewrite_trim_plan(rewrite_trim_plan);
        Ok(committed)
    }

    fn commit_mutation<T>(&mut self, value: T) -> Result<T> {
        if !self.filesystem.mutation_recorded_commit_group_write {
            let _accepted_by_commit_group = self.record_mutation_commit_group_write(0);
        }

        if self.filesystem.auto_commit {
            return self.force_commit(value);
        }

        // Deferred commit: track mutations and apply backpressure
        // when the uncommitted count exceeds the configured threshold.
        // This bounds memory usage and crash-loss exposure — analogous
        // to ZFS's commit_group open→quiesce transition when the open commit_group fills.
        self.filesystem.uncommitted_mutation_count =
            self.filesystem.uncommitted_mutation_count.saturating_add(1);

        if self.filesystem.uncommitted_mutation_count >= self.filesystem.max_uncommitted_mutations
            || (!self.filesystem.in_transaction && self.filesystem.commit_group.should_quiesce())
        {
            return self.force_commit(value);
        }

        Ok(value)
    }

    fn commit_with_cleanup(&mut self) -> Result<()> {
        self.do_commit()?;
        self.discard_mutation_delta();
        // Run deferred cleanup only after a successful commit.
        #[cfg(feature = "data-policy")]
        if let Some(ref mut engine) = self.filesystem.cleanup_engine {
            engine.run_cleanup_pass();
        }
        Ok(())
    }

    /// Force a synchronous commit, resetting the deferred mutation counter.
    fn force_commit<T>(&mut self, value: T) -> Result<T> {
        self.filesystem.uncommitted_mutation_count = 0;
        match self.commit_with_cleanup() {
            Ok(()) => Ok(value),
            Err(err) => {
                if !err.keeps_live_state_on_error() {
                    self.rollback_mutation_delta();
                }
                Err(err)
            }
        }
    }

    /// Publish the mounted rename before acknowledging it, even on carriers
    /// that do not forward a later mount-wide sync. A failed final barrier
    /// fences the owner without rolling back an already selected root.
    pub(crate) fn commit_mounted_rename_acknowledgement(&mut self) -> Result<()> {
        self.force_commit(())?;
        self.finish_scoped_sync()
    }

    /// Synchronously publish a whole-state replacement for
    /// `rollback_to_snapshot`.
    ///
    /// The full previous state is restored when publication fails before the
    /// root boundary. An uncertain root publication keeps the replacement
    /// live and fenced until reopen, because selecting either in-memory state
    /// would otherwise guess which root became durable.
    fn commit_state_replacement<T>(
        &mut self,
        previous_state: FileSystemState,
        value: T,
    ) -> Result<T> {
        self.filesystem.uncommitted_mutation_count = 0;
        match self.do_commit() {
            Ok(()) => {
                self.discard_mutation_delta();
                Ok(value)
            }
            Err(err) => {
                if matches!(&err, FileSystemError::PublishOutcomeUncertain { .. }) {
                    if !self.filesystem.mutation_requires_reopen {
                        self.arm_mutation_reopen_fence();
                    }
                    self.discard_mutation_delta();
                } else if self.filesystem.mutation_delta.is_some() {
                    // `do_commit` discards the delta once the new root is
                    // durably published. Restore only while rollback
                    // authority still exists.
                    self.filesystem.state = previous_state;
                    self.rollback_mutation_delta();
                    self.clear_metalogue_dirty_tracking()?;
                }
                Err(err)
            }
        }
    }

    /// Set the maximum number of deferred mutations before a forced commit.
    /// Lower values reduce memory pressure and crash-loss exposure at the
    /// cost of more frequent synchronous commits.  Default: 256.
    pub fn set_max_uncommitted_mutations(&mut self, max: u64) -> Result<()> {
        self.ensure_mutation_allowed("set mounted uncommitted-mutation limit")?;
        self.filesystem.max_uncommitted_mutations = max;
        self.filesystem
            .intent_log
            .set_deferred_mutation_bound(usize::try_from(max).unwrap_or(usize::MAX));
        Ok(())
    }

    /// Return the current count of uncommitted mutations.
    pub fn uncommitted_mutation_count(&self) -> u64 {
        self.filesystem.uncommitted_mutation_count
    }

    pub fn set_auto_commit(&mut self, enabled: bool) -> Result<()> {
        self.ensure_mutation_allowed("set mounted auto-commit policy")?;
        if enabled && !self.filesystem.auto_commit {
            // Flush any deferred mutations accumulated under manual mode
            // before switching to auto-commit.
            self.filesystem.uncommitted_mutation_count = 0;
        }
        self.filesystem.auto_commit = enabled;
        Ok(())
    }

    pub fn set_commit_group_throughput_profile(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("set mounted commit-group profile")?;
        self.filesystem.commit_group.config = CommitGroupConfig::throughput();
        Ok(())
    }

    pub fn begin_transaction(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("begin transaction")?;
        if self.filesystem.in_transaction {
            return Err(FileSystemError::Unsupported {
                operation: "begin_transaction",
                reason: "a transaction is already in progress",
            });
        }
        self.begin_mutation("begin transaction")?;
        self.filesystem.in_transaction = true;
        Ok(())
    }

    pub fn commit_transaction(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("commit transaction")?;
        if !self.filesystem.in_transaction {
            return Err(FileSystemError::Unsupported {
                operation: "commit_transaction",
                reason: "no transaction is in progress",
            });
        }
        let result = self.do_commit();
        self.filesystem.in_transaction = false;
        if let Err(ref err) = result {
            if !err.keeps_live_state_on_error() {
                // Rollback BEFORE discarding delta so the snapshot is available.
                self.rollback_mutation_delta();
            }
        }
        self.discard_mutation_delta();
        result
    }

    pub fn rollback_transaction(&mut self) -> Result<()> {
        if !self.filesystem.in_transaction {
            return Err(FileSystemError::Unsupported {
                operation: "rollback_transaction",
                reason: "no active transaction to roll back",
            });
        }
        self.rollback_mutation_delta();
        self.filesystem.inode_cache.borrow_mut().clear();
        self.filesystem.in_transaction = false;
        Ok(())
    }

    // ── transaction guard integration (§5 of #1190) ────────────────

    /// Begin an explicit transaction, returning an RAII guard.
    ///
    /// Mutations accumulate in the filesystem in-memory state and are
    /// published atomically when `TransactionGuard::commit` is called.
    /// If the guard is dropped without committing, the transaction is
    /// automatically aborted and state is rolled back.
    pub fn begin_guarded_transaction(&mut self) -> Result<transaction::TransactionGuard<'_>> {
        self.ensure_mutation_allowed("begin guarded transaction")?;
        if self.filesystem.in_transaction {
            return Err(FileSystemError::Unsupported {
                operation: "begin_guarded_transaction",
                reason: "a transaction is already in progress",
            });
        }
        self.begin_mutation("begin guarded transaction")?;
        self.filesystem.in_transaction = true;
        Ok(transaction::TransactionGuard::new(self))
    }

    /// Internal: called by TransactionGuard::commit().
    pub(crate) fn commit_transaction_inner(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("commit guarded transaction")?;
        if !self.filesystem.in_transaction {
            return Err(FileSystemError::Unsupported {
                operation: "commit_transaction_inner",
                reason: "no transaction is in progress",
            });
        }
        let result = self.do_commit();
        self.filesystem.in_transaction = false;
        if let Err(ref err) = result {
            if !err.keeps_live_state_on_error() {
                // Rollback BEFORE discarding delta so the snapshot is available.
                self.rollback_mutation_delta();
            }
        }
        self.discard_mutation_delta();
        result
    }

    /// Internal: called by TransactionGuard::abort() and Drop.
    pub(crate) fn abort_transaction_inner(&mut self) -> Result<()> {
        if !self.filesystem.in_transaction {
            return Ok(()); // already aborted or never started
        }
        self.rollback_mutation_delta();
        self.filesystem.inode_cache.borrow_mut().clear();
        self.filesystem.in_transaction = false;
        Ok(())
    }

    /// Abort the active transaction (alias for rollback_transaction).
    /// Discards all mutations made since `begin_transaction` and
    /// restores the pre-transaction state.
    pub fn abort_transaction(&mut self) -> Result<()> {
        self.rollback_transaction()
    }

    pub fn commit(&mut self) -> Result<()> {
        self.do_commit()
    }

    pub fn commit_if_dirty(&mut self) -> Result<()> {
        self.do_commit()
    }

    /// Record a sync write intent for bounded-latency acknowledgement.
    ///
    /// Writes the intent to the log, syncs it to durable storage, and returns
    /// `IntentLogReplyState::IntentDurable`. On pressure or refusal, the caller
    /// should fall back to the full `do_commit()` path.
    /// Record a sync write intent alongside the data payload.
    ///
    /// The payload is durably stored (via the object store) so that crash
    /// replay can re-apply the write if the full commit didn't land.
    pub fn sync_write_intent(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
        payload_digest: IntegrityDigest64,
        payload: &[u8],
    ) -> Result<IntentLogReplyState> {
        self.ensure_mutation_allowed("record synchronous write intent")?;
        let payload_len =
            u64::try_from(payload.len()).map_err(|_| FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        if payload_len != length {
            return Err(FileSystemError::CorruptState {
                reason: "sync write intent payload length does not match the recorded range",
            });
        }
        let _write_end = offset
            .checked_add(length)
            .ok_or(FileSystemError::SizeOverflow {
                requested: u64::MAX,
            })?;
        if tidefs_local_object_store::checksum64(payload) != payload_digest {
            return Err(FileSystemError::CorruptState {
                reason: "sync write intent payload digest does not match the recorded digest",
            });
        }
        let current_data_version = self
            .state
            .inodes
            .get(&inode_id)
            .filter(|inode| inode.is_file_like())
            .map(|inode| inode.data_version)
            .ok_or(FileSystemError::CorruptState {
                reason: "sync write intent references a missing or non-file inode",
            })?;
        let committed_root = self.selected_committed_root_summary()?;
        let root_anchor = IntentLogRootAnchor::from_committed_root_summary(&committed_root);
        if self
            .intent_log
            .pending_entries()
            .iter()
            .rev()
            .find(|entry| entry.entry_kind.references_data_inode(inode_id))
            .is_some_and(|entry| entry.root_anchor != root_anchor)
        {
            return Err(FileSystemError::CorruptState {
                reason: "sync write intent would mix different committed-root bases",
            });
        }
        let candidate_target =
            next_generation_after(self.filesystem.state.generation.max(current_data_version));
        let pending_versions = self
            .intent_log
            .latest_pending_data_versions_for_inode(inode_id);
        let (base_data_version, intent_generation) = match pending_versions {
            Some((pending_base, pending_target)) if pending_target == candidate_target => {
                (pending_base, pending_target)
            }
            Some((_pending_base, pending_target)) => {
                let base = current_data_version.max(pending_target);
                (
                    base,
                    next_generation_after(self.filesystem.state.generation.max(base)),
                )
            }
            None => (current_data_version, candidate_target),
        };
        // Sync writes get high throughput allocation to avoid intent-log backpressure.
        self.store
            .pool_mut()
            .set_scheduling_class(IoClass::SyncData);
        if !self.filesystem.commit_group.record_write(length) {
            self.record_unmet_floor_ack_refusal(
                LocalAckOperation::SyncWrite,
                LocalAckReceiptTarget::range(inode_id.get(), offset, length),
                StorageIntentGuaranteeClass::LocalIntent,
                StorageIntentGuaranteeClass::VolatileLocal,
                StorageIntentRefusalReason::NoLegalReceiptSet,
            );
            return Ok(IntentLogReplyState::Refused);
        }
        let timestamp_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        // Store the write payload durably so that crash replay can
        // recover it even when the content manifest was never committed.
        self.filesystem
            .intent_log
            .write_next_data_payload(self.store.pool_mut(), payload)?;

        let accepted = self.filesystem.intent_log.append(
            self.store.pool_mut().raw_primary_store_mut(),
            IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset,
                length,
                payload_digest,
                base_data_version,
                data_version: intent_generation,
            },
            root_anchor,
            timestamp_ns,
        )?;

        if !accepted {
            // Pressure threshold exceeded — caller must fall back to full commit
            self.record_unmet_floor_ack_refusal(
                LocalAckOperation::SyncWrite,
                LocalAckReceiptTarget::range(inode_id.get(), offset, length),
                StorageIntentGuaranteeClass::LocalIntent,
                StorageIntentGuaranteeClass::VolatileLocal,
                StorageIntentRefusalReason::NoLegalReceiptSet,
            );
            return Ok(IntentLogReplyState::Refused);
        }

        self.filesystem
            .intent_log
            .sync(self.store.pool_mut().raw_primary_store_mut())?;

        // Keep the committed inode anchored to its current Pool-readable
        // content until replay has produced replacement chunks and receipts.
        // do_commit() folds this payload through the Pool before publishing a
        // root and clearing the now-redundant intent record.
        self.mark_inode_content_dirty(inode_id);
        self.mark_inode_metadata_dirty(inode_id);

        self.record_durable_intent_ack_receipt(
            LocalAckOperation::SyncWrite,
            LocalAckReceiptTarget::range(inode_id.get(), offset, length),
            Some(payload_digest.0),
        );
        Ok(IntentLogReplyState::IntentDurable)
    }

    #[cfg(test)]
    pub(crate) fn namespace_create_intent(
        &mut self,
        parent_inode_id: InodeId,
        entry: NamespaceEntry,
        inode: &InodeRecord,
    ) -> Result<IntentLogReplyState> {
        self.ensure_mutation_allowed("record namespace create intent")?;
        let committed_root = self.selected_committed_root_summary()?;
        let root_anchor = IntentLogRootAnchor::from_committed_root_summary(&committed_root);
        let timestamp_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let accepted = MountedMetadataIntentRawStateAuthority::raw_metadata_only(
            &mut self.filesystem.intent_log,
            self.store.pool_mut(),
        )
        .append_create_and_sync(
            NamespaceCreateIntentRecord {
                parent_inode_id,
                entry,
                inode: inode.clone(),
            },
            root_anchor,
            timestamp_ns,
        )?;

        if !accepted {
            return Ok(IntentLogReplyState::Refused);
        }

        Ok(IntentLogReplyState::IntentDurable)
    }

    pub(crate) fn namespace_create_group_commit_intent(
        &mut self,
        parent_inode_id: InodeId,
        entry: NamespaceEntry,
        inode: &InodeRecord,
    ) -> Result<IntentLogReplyState> {
        self.ensure_mutation_allowed("record grouped namespace create intent")?;
        let committed_root = self.selected_committed_root_summary()?;
        let root_anchor = IntentLogRootAnchor::from_committed_root_summary(&committed_root);
        let timestamp_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        MountedMetadataIntentRawStateAuthority::raw_metadata_only(
            &mut self.filesystem.intent_log,
            self.store.pool_mut(),
        )
        .append_create_for_group_commit(
            NamespaceCreateIntentRecord {
                parent_inode_id,
                entry,
                inode: inode.clone(),
            },
            root_anchor,
            timestamp_ns,
        )
    }

    #[cfg(test)]
    pub(crate) fn metadata_setattr_intent(
        &mut self,
        updated_inode: &InodeRecord,
    ) -> Result<IntentLogReplyState> {
        self.ensure_mutation_allowed("record metadata setattr intent")?;
        let committed_root = self.selected_committed_root_summary()?;
        let root_anchor = IntentLogRootAnchor::from_committed_root_summary(&committed_root);
        let timestamp_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let accepted = MountedMetadataIntentRawStateAuthority::raw_metadata_only(
            &mut self.filesystem.intent_log,
            self.store.pool_mut(),
        )
        .append_setattr_and_sync(updated_inode.clone(), root_anchor, timestamp_ns)?;

        if !accepted {
            return Ok(IntentLogReplyState::Refused);
        }

        Ok(IntentLogReplyState::IntentDurable)
    }

    pub(crate) fn metadata_setattr_group_commit_intent(
        &mut self,
        updated_inode: &InodeRecord,
    ) -> Result<IntentLogReplyState> {
        self.ensure_mutation_allowed("record grouped metadata setattr intent")?;
        let committed_root = self.selected_committed_root_summary()?;
        let root_anchor = IntentLogRootAnchor::from_committed_root_summary(&committed_root);
        let timestamp_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        MountedMetadataIntentRawStateAuthority::raw_metadata_only(
            &mut self.filesystem.intent_log,
            self.store.pool_mut(),
        )
        .append_setattr_for_group_commit(updated_inode.clone(), root_anchor, timestamp_ns)
    }

    /// Flush the intent log if the adaptive flush interval has elapsed
    /// or the batch-size threshold has been reached. Returns true if a
    /// flush was performed.
    ///
    /// Callers should invoke this periodically (e.g., at the top of each
    /// FUSE write-handler tick) so that time-based group-commit batching
    /// can coalesce entries without waiting for the next explicit sync.
    pub fn flush_intent_log_if_needed(&mut self) -> Result<bool> {
        self.ensure_mutation_allowed("flush mounted intent log")?;
        self.filesystem
            .intent_log
            .flush_if_needed(self.store.pool_mut().raw_primary_store_mut())
    }

    /// Return the current pending (unflushed) intent log entry count.
    /// Return a snapshot of fsync/fdatasync instrumentation counters.
    ///
    /// Counters track call frequency, cumulative latency, and fast-path
    /// vs fallback-path selection. Use for observability and benchmarking.
    #[must_use]
    pub fn fsync_stats_snapshot(&self) -> FsyncStatsSnapshot {
        self.filesystem.fsync_stats.snapshot()
    }

    pub fn intent_log_pending(&self) -> usize {
        self.filesystem.intent_log.pending_flush_count()
    }

    /// Number of entries currently in the intent log (flushed + pending).
    pub fn intent_log_entry_count(&self) -> usize {
        self.filesystem.intent_log.len()
    }

    /// True when the intent log has no entries at all.
    pub fn intent_log_is_empty(&self) -> bool {
        self.filesystem.intent_log.is_empty()
    }

    /// Latest local ack receipt emitted by a sync-style write or barrier path.
    #[must_use]
    pub fn latest_local_ack_receipt(&self) -> Option<LocalAckReceipt> {
        self.filesystem.ack_receipts.latest()
    }

    /// Snapshot the bounded local ack receipt window.
    #[must_use]
    pub fn local_ack_receipts_snapshot(&self) -> Vec<LocalAckReceipt> {
        self.filesystem.ack_receipts.snapshot()
    }

    /// Attach a bounded, best-effort sink for mounted validation diagnostics.
    ///
    /// The sink receives copies of subsequently recorded receipts. It is not
    /// a durable receipt ledger, operator interface, or acknowledgment gate.
    pub fn set_local_ack_receipt_diagnostic_sink(
        &mut self,
        sink: std::sync::mpsc::SyncSender<LocalAckReceipt>,
    ) -> Result<()> {
        self.ensure_mutation_allowed("set mounted acknowledgement diagnostic sink")?;
        self.filesystem.ack_receipts.set_diagnostic_sink(sink);
        Ok(())
    }

    /// Record an O_DSYNC data-range receipt after its durable local intent is synced.
    #[must_use]
    pub fn record_odsync_data_range_ack_receipt(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
        payload_digest: IntegrityDigest64,
    ) -> Result<LocalAckReceipt> {
        self.ensure_mutation_allowed("record mounted O_DSYNC acknowledgement")?;
        Ok(self.record_durable_intent_ack_receipt(
            LocalAckOperation::Odsync,
            LocalAckReceiptTarget::range(inode_id.get(), offset, length),
            Some(payload_digest.0),
        ))
    }

    /// Record a shared writable mmap MS_SYNC receipt after local intent is durable.
    #[must_use]
    pub fn record_shared_mmap_msync_ack_receipt(
        &mut self,
        inode_id: InodeId,
        offset: u64,
        length: u64,
        payload_digest: IntegrityDigest64,
    ) -> Result<LocalAckReceipt> {
        self.ensure_mutation_allowed("record mounted shared-mmap acknowledgement")?;
        Ok(self.record_durable_intent_ack_receipt(
            LocalAckOperation::SharedMmapMsync,
            LocalAckReceiptTarget::range(inode_id.get(), offset, length),
            Some(payload_digest.0),
        ))
    }

    fn record_durable_intent_ack_receipt(
        &mut self,
        operation: LocalAckOperation,
        target: LocalAckReceiptTarget,
        payload_or_replay_digest: Option<u64>,
    ) -> LocalAckReceipt {
        let sequence = self.filesystem.ack_receipts.next_sequence();
        let receipt =
            LocalAckReceipt::durable_intent(sequence, operation, target, payload_or_replay_digest);
        self.filesystem.ack_receipts.record(receipt);
        receipt
    }

    fn record_full_local_placement_ack_receipt(
        &mut self,
        operation: LocalAckOperation,
        target: LocalAckReceiptTarget,
        payload_or_replay_digest: Option<u64>,
    ) -> LocalAckReceipt {
        let sequence = self.filesystem.ack_receipts.next_sequence();
        let receipt = LocalAckReceipt::full_local_placement(
            sequence,
            operation,
            target,
            payload_or_replay_digest,
        );
        self.filesystem.ack_receipts.record(receipt);
        receipt
    }

    fn record_unmet_floor_ack_refusal(
        &mut self,
        operation: LocalAckOperation,
        target: LocalAckReceiptTarget,
        requested_ack_floor: StorageIntentGuaranteeClass,
        earned_ack_class: StorageIntentGuaranteeClass,
        reason: StorageIntentRefusalReason,
    ) -> LocalAckReceipt {
        let sequence = self.filesystem.ack_receipts.next_sequence();
        let receipt = LocalAckReceipt::refused_unmet_floor(
            sequence,
            operation,
            target,
            requested_ack_floor,
            earned_ack_class,
            reason,
        );
        self.filesystem.ack_receipts.record(receipt);
        receipt
    }

    fn inode_has_pending_sync_work(&self, inode_id: InodeId) -> bool {
        self.filesystem.state.dirty_content.contains(&inode_id)
            || self.filesystem.state.dirty_inodes.contains(&inode_id)
            || self.filesystem.dirty_set.dirty_inodes.contains(&inode_id)
            || self
                .filesystem
                .intent_log
                .has_pending_data_for_inode(inode_id)
    }

    fn directory_has_pending_sync_work(&self, inode_id: InodeId) -> bool {
        self.filesystem.state.dirty_dirs.contains(&inode_id)
            || self.filesystem.state.dirty_inodes.contains(&inode_id)
            || self.filesystem.dirty_set.dirty_dirs.contains(&inode_id)
            || self.filesystem.dirty_set.dirty_inodes.contains(&inode_id)
            || self
                .filesystem
                .intent_log
                .has_pending_namespace_for_dir(inode_id)
    }

    fn finish_scoped_sync(&mut self) -> Result<()> {
        if let Err(error) = self.store.pool_mut().sync_all() {
            // Commit may already have cleared dirty tracking. An uncertain
            // final barrier cannot be retried through the clean shortcut.
            self.arm_mutation_reopen_fence();
            return Err(error.into());
        }
        Ok(())
    }

    fn record_fsync_stats(&self, started: Instant) {
        self.filesystem
            .fsync_stats
            .fsync_count
            .fetch_add(1, Ordering::Relaxed);
        self.filesystem
            .fsync_stats
            .fsync_total_ns
            .fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    pub fn fsync_file(&mut self, path: impl AsRef<str>) -> Result<()> {
        self.ensure_mutation_allowed("synchronize mounted file")?;
        check_crash_hook(CrashInjectionPoint::OpFsyncBeforeFlush);
        let started = Instant::now();
        let attr = self.stat(path.as_ref())?;
        self.flush_write_buffer(attr.inode_id)?;
        if !self.inode_has_pending_sync_work(attr.inode_id) {
            self.record_fsync_stats(started);
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::Fsync,
                LocalAckReceiptTarget::inode(attr.inode_id.get()),
                None,
            );
            return Ok(());
        }
        // Flush pending entries for this inode before the committed-root
        // barrier. They remain replayable until do_commit() folds their
        // payload through Pool receipt authority, publishes the replacement
        // root, and clears the covered entries.
        if self
            .filesystem
            .intent_log
            .has_pending_data_for_inode(attr.inode_id)
        {
            self.filesystem
                .intent_log
                .flush_and_sync(self.store.pool_mut().raw_primary_store_mut())?;
            // Flushed intent-log entries remain replayable until the
            // do_commit() below publishes their replacement root.
            self.store
                .pool_mut()
                .sync_all()
                .map_err(FileSystemError::from)?;
            self.filesystem
                .fsync_stats
                .fsync_intent_log_fast_path_count
                .fetch_add(1, Ordering::Relaxed);
            // Fall through to do_commit() — committed-root commit is the
            // primary durability path; intent-log replay recovered during
            // the next pool import (LocalObjectStore::open segment_replay,
            // ReplayEngine::replay_intent_log) provides an additional safety net.
        }
        self.do_commit()?;
        let result = self.finish_scoped_sync();
        self.filesystem
            .fsync_stats
            .fsync_do_commit_fallback_count
            .fetch_add(1, Ordering::Relaxed);
        self.record_fsync_stats(started);
        if result.is_ok() {
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::Fsync,
                LocalAckReceiptTarget::inode(attr.inode_id.get()),
                None,
            );
        }
        result
    }

    /// Synchronize one file through the canonical fdatasync root authority.
    pub fn fsync_data_only_file(&mut self, path: impl AsRef<str>) -> Result<()> {
        self.ensure_mutation_allowed("synchronize mounted file data")?;
        check_crash_hook(CrashInjectionPoint::OpFsyncBeforeFlush);
        let attr = self.stat(path.as_ref())?;
        self.fdatasync_inode(attr.inode_id, true)
    }

    /// Flush a single file for the FUSE close path.
    ///
    /// `FUSE_FLUSH` is close bookkeeping, not a durability barrier.  It
    /// drains this file's in-memory write buffer so subsequent live reads
    /// observe the latest bytes, but it deliberately does not publish a
    /// committed root or sync the object store.  Callers that need durability
    /// must use `fsync_file`, `fsync_directory`, or `sync_all`.
    pub fn flush_file(
        &mut self,
        path: impl AsRef<str>,
        _ino: u64,
        _fh: u64,
        _lock_owner: u64,
    ) -> Result<()> {
        self.ensure_mutation_allowed("flush mounted file")?;
        let attr = self.stat(path.as_ref())?;
        self.flush_write_buffer(attr.inode_id)
    }

    pub fn fsync_all(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("synchronize mounted filesystem")?;
        let started = Instant::now();
        self.do_commit()?;
        let result = self
            .store
            .pool_mut()
            .sync_all()
            .map_err(FileSystemError::from);
        self.filesystem
            .fsync_stats
            .fsync_all_count
            .fetch_add(1, Ordering::Relaxed);
        self.filesystem
            .fsync_stats
            .fsync_total_ns
            .fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if result.is_ok() {
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::Syncfs,
                LocalAckReceiptTarget::FILESYSTEM,
                None,
            );
        }
        result
    }

    /// Wait on the TXG durability fence for a single inode.
    ///
    /// This is an explicit barrier-based wait that blocks until the commit group
    /// containing `ino`'s dirty data has been committed. Unlike `fsync_file`,
    /// this does NOT perform the commit itself -- it assumes another thread
    /// or the auto-commit path will commit the transaction group.
    ///
    /// Use this when:
    /// - The caller knows the commit will happen elsewhere (auto-commit timer,
    ///   batch flush, or a coordinating thread).
    /// - You want to measure the wall-clock time between the fsync request and
    ///   the actual durable publication point.
    ///
    /// # Errors
    ///
    /// Returns `FileSystemError::Store` if the wait is interrupted.
    /// Returns `Ok(())` immediately if the inode has no dirty data registered
    /// with the sync gate.
    pub fn fsync_wait_barrier(&self, ino: u64) -> Result<()> {
        let started = Instant::now();
        let sync = CommitGroupSync::new(self.filesystem.sync_gate.clone());
        let result = sync.fsync(ino).map_err(|e| {
            FileSystemError::Store(tidefs_local_object_store::StoreError::Io {
                operation: "fsync_barrier_wait",
                path: std::path::PathBuf::from(format!("ino={ino}")),
                source: std::io::Error::other(format!("{e:?}")),
            })
        });
        self.filesystem
            .fsync_stats
            .fsync_barrier_wait_count
            .fetch_add(1, Ordering::Relaxed);
        self.filesystem
            .fsync_stats
            .fsync_barrier_wait_ns
            .fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        result
    }

    /// Wait on the TXG durability fence for the entire filesystem (syncfs).
    ///
    /// This blocks until all pending transaction groups have been committed
    /// and synced. Like `fsync_wait_barrier`, this does NOT perform the commit
    /// itself.
    ///
    /// # Errors
    ///
    /// Returns `FileSystemError::Store` if the wait is interrupted.
    pub fn syncfs_wait_barrier(&self) -> Result<()> {
        let started = Instant::now();
        let sync = CommitGroupSync::new(self.filesystem.sync_gate.clone());
        let result = sync.syncfs().map_err(|e| {
            FileSystemError::Store(tidefs_local_object_store::StoreError::Io {
                operation: "syncfs_barrier_wait",
                path: std::path::PathBuf::from("syncfs"),
                source: std::io::Error::other(format!("{e:?}")),
            })
        });
        self.filesystem
            .fsync_stats
            .fsync_barrier_wait_count
            .fetch_add(1, Ordering::Relaxed);
        self.filesystem
            .fsync_stats
            .fsync_barrier_wait_ns
            .fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        result
    }

    /// Return the durable commit group id -- the highest TXG known to be committed.
    ///
    /// This is the sync gate's view of durability and advances on every
    /// successful `notify_committed` call.
    #[must_use]
    pub fn durable_commit_group(&self) -> u64 {
        self.filesystem.sync_gate.durable_commit_group().0
    }

    pub fn fsync_data_only(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("synchronize filesystem data")?;
        // Filesystem-scoped fdatasync covers every accepted dirty range and
        // every root field needed to recover those ranges.  Publish once
        // through the same root authority as per-inode fdatasync.
        self.flush_all_write_buffers()?;
        let dirty_inodes: Vec<InodeId> = self
            .filesystem
            .state
            .dirty_content
            .iter()
            .copied()
            .collect();
        for inode_id in &dirty_inodes {
            let record = self
                .state
                .inodes
                .get(inode_id)
                .ok_or(FileSystemError::CorruptState {
                    reason: "dirty content inode not found in state",
                })?;
            validate_versioned_content_with_pool_in_keyspace(
                self.store.pool(),
                record,
                self.object_keyspace(),
            )?;
        }
        let had_pending_intent = self.filesystem.intent_log.pending_flush_count() > 0;
        self.do_commit()?;
        self.store
            .pool_mut()
            .sync_all()
            .map_err(FileSystemError::from)?;
        if !dirty_inodes.is_empty() || had_pending_intent {
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::Fdatasync,
                LocalAckReceiptTarget::FILESYSTEM,
                None,
            );
        }
        Ok(())
    }

    /// Sync a single inode to stable storage (fsync semantics).
    ///
    /// Like `fsync_file` but operates directly on an `InodeId` without
    /// path resolution. This is the storage-internal primitive that
    /// `VfsEngine::fsync` calls after translating the FUSE file handle
    /// into an inode id.
    ///
    /// Uses the intent log fast path when pending write-intent entries
    /// exist for the inode; otherwise falls through to a targeted
    /// content-object flush for just this inode's dirty data. If the
    /// inode has no dirty content, the call is a no-op (idempotent).
    pub fn sync_inode(&mut self, inode_id: InodeId) -> Result<()> {
        self.ensure_mutation_allowed("synchronize mounted inode")?;
        check_crash_hook(CrashInjectionPoint::OpFsyncBeforeFlush);
        self.flush_write_buffer(inode_id)?;
        let started = Instant::now();

        // A prior committed-root barrier already covers a clean inode. Do not
        // publish unrelated dirty state or force another Pool-wide barrier for
        // an idempotent fsync request.
        if !self.inode_has_pending_sync_work(inode_id) {
            self.record_fsync_stats(started);
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::Fsync,
                LocalAckReceiptTarget::inode(inode_id.get()),
                None,
            );
            return Ok(());
        }

        // Flush pending write intents to durable storage first.
        // Committed-root commit through do_commit() is the primary durability
        // path; intent-log replay recovered during the next pool import
        // (LocalObjectStore::open segment_replay, ReplayEngine::replay_intent_log)
        // provides an additional safety net.
        if self
            .filesystem
            .intent_log
            .has_pending_data_for_inode(inode_id)
        {
            self.filesystem
                .intent_log
                .flush_and_sync(self.store.pool_mut().raw_primary_store_mut())?;
            self.filesystem
                .fsync_stats
                .fsync_intent_log_fast_path_count
                .fetch_add(1, Ordering::Relaxed);
            // Fall through to do_commit() — committed-root commit is the
            // primary durability path; intent-log replay recovered during
            // the next pool import (LocalObjectStore::open segment_replay,
            // ReplayEngine::replay_intent_log) provides an additional safety net.
        }

        // Full metadata + data commit_group commit (matches `fsync_file`).
        // `do_commit` persists all dirty inode records, namespace,
        // extent maps, and content manifests so that the inode and its
        // data survive a crash consistently.
        self.do_commit()?;
        let result = self.finish_scoped_sync();
        self.filesystem
            .fsync_stats
            .fsync_do_commit_fallback_count
            .fetch_add(1, Ordering::Relaxed);
        self.record_fsync_stats(started);
        if result.is_ok() {
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::Fsync,
                LocalAckReceiptTarget::inode(inode_id.get()),
                None,
            );
        }
        result
    }

    /// Synchronize one inode through the canonical fdatasync root authority.
    pub fn sync_inode_data_only(&mut self, inode_id: InodeId) -> Result<()> {
        check_crash_hook(CrashInjectionPoint::OpFsyncBeforeFlush);
        self.fdatasync_inode(inode_id, true)
    }

    /// Drain all dirty inodes, ensuring every file with pending writes
    /// has its content objects committed to stable storage.
    ///
    /// This is a convenience that iterates the `dirty_content` set and
    /// flushes each inode individually. For a full transaction-group
    /// commit that also syncs metadata, use `fsync_all` instead.
    pub fn sync_all_dirty(&mut self) -> Result<()> {
        self.ensure_mutation_allowed("synchronize all dirty inode data")?;
        // DirtySet includes accepted buffered writes. Materialize every
        // buffered inode before walking dirty_content so flush_all cannot
        // report success while only syncing the prior Pool-visible version.
        self.flush_all_write_buffers()?;
        let dirty_inodes: Vec<InodeId> = self
            .filesystem
            .state
            .dirty_content
            .iter()
            .copied()
            .collect();
        for inode_id in &dirty_inodes {
            let record = self
                .state
                .inodes
                .get(inode_id)
                .ok_or(FileSystemError::CorruptState {
                    reason: "dirty content inode not found in state during sync_all_dirty",
                })?;
            validate_versioned_content_with_pool_in_keyspace(
                self.store.pool(),
                record,
                self.object_keyspace(),
            )?;
        }
        self.store
            .pool_mut()
            .sync_all()
            .map_err(FileSystemError::from)?;
        for inode_id in &dirty_inodes {
            self.mark_content_clean(*inode_id);
        }
        if !dirty_inodes.is_empty() {
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::Fdatasync,
                LocalAckReceiptTarget::FILESYSTEM,
                None,
            );
        }
        Ok(())
    }
    /// Issue a data-only durability barrier for a single inode.
    ///
    /// `fdatasync` may omit metadata unrelated to retrieving the file data, but
    /// it cannot acknowledge content whose size, extents, or inode remain
    /// unreachable from the recovery root.  The current mounted authority
    /// publishes the complete dirty filesystem root here.  A narrower future
    /// implementation must retain the same recovery boundary.
    pub fn fdatasync_inode(&mut self, inode_id: InodeId, datasync: bool) -> Result<()> {
        self.ensure_mutation_allowed("synchronize mounted inode data")?;
        let started = Instant::now();

        let had_dirty_buffer = self
            .write_buffers
            .get(&inode_id)
            .is_some_and(|buffer| !buffer.is_empty());
        self.flush_write_buffer(inode_id)?;

        if datasync && !had_dirty_buffer && !self.filesystem.state.dirty_content.contains(&inode_id)
        {
            return Ok(());
        }

        let record = self
            .state
            .inodes
            .get(&inode_id)
            .ok_or(FileSystemError::NotFound {
                path: format!("inode {inode_id:?}"),
            })?;
        // Validate the same Pool placement authority that recovery will use,
        // then publish the root that makes the bytes reachable.  `do_commit`
        // owns the clean transition and real commit-group sync gate; a
        // content-only store flush cannot substitute for that root authority.
        let _ = self.read_committed_content_layout(inode_id, record)?;
        self.do_commit()?;
        self.finish_scoped_sync()?;
        self.record_full_local_placement_ack_receipt(
            LocalAckOperation::Fdatasync,
            LocalAckReceiptTarget::inode(inode_id.get()),
            None,
        );
        self.filesystem
            .fsync_stats
            .fdatasync_count
            .fetch_add(1, Ordering::Relaxed);
        self.filesystem
            .fsync_stats
            .fdatasync_total_ns
            .fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Ok(())
    }

    pub fn has_dirty_metadata(&self) -> bool {
        !self.filesystem.state.dirty_inodes.is_empty()
            || !self.filesystem.state.dirty_dirs.is_empty()
    }

    /// Ensure directory entry mutations for `path` are durable (§6 of #1190).
    ///
    /// For low-latency sync, the intent log fast path is used when available.
    /// Falls back to a forced commit_group sync when the intent log is disabled or
    /// the log device is not configured.
    ///
    /// Per §6.6 of the design spec, this must also cover rename atomicity:
    /// after a crash, either the old name or the new name exists, never both.
    pub fn fsync_directory(&mut self, path: impl AsRef<str>) -> Result<()> {
        self.fsync_directory_with_withdrawal(path.as_ref(), &|| {})
    }

    fn fsync_directory_with_withdrawal(&mut self, path: &str, withdraw: &impl Fn()) -> Result<()> {
        self.ensure_mutation_allowed("synchronize directory")?;
        check_crash_hook(CrashInjectionPoint::OpFsyncBeforeFlush);
        let started = Instant::now();
        let attr = self.stat(path)?;
        if attr.kind() != NodeKind::Dir {
            return Err(FileSystemError::NotDirectory {
                path: path.to_string(),
            });
        }
        if !self.directory_has_pending_sync_work(attr.inode_id) {
            self.record_fsync_stats(started);
            self.record_full_local_placement_ack_receipt(
                LocalAckOperation::FsyncDirectory,
                LocalAckReceiptTarget::inode(attr.inode_id.get()),
                None,
            );
            return Ok(());
        }
        // A dirty directory sync can commit all dirty state and run reclaim.
        withdraw();
        // Flush pending NamespaceSyncIntent entries before the committed-root
        // barrier. They remain replayable until do_commit() publishes the
        // already-applied namespace state and clears the covered entries.
        if self
            .filesystem
            .intent_log
            .has_pending_namespace_for_dir(attr.inode_id)
        {
            self.filesystem
                .intent_log
                .flush_and_sync(self.store.pool_mut().raw_primary_store_mut())?;
            self.filesystem
                .fsync_stats
                .fsync_intent_log_fast_path_count
                .fetch_add(1, Ordering::Relaxed);
            // Fall through to do_commit() — committed-root commit is the
            // primary durability path; intent-log replay recovered during
            // the next pool import (LocalObjectStore::open segment_replay,
            // ReplayEngine::replay_intent_log) provides an additional safety net.
        }
        // Full commit to make directory state durable through committed-root.
        // The scoped-sync contract (§6.5): sync the directory inode record,
        // dirty parent entries, and the target inode.  For now, do_commit()
        // syncs all dirty state. Review debt TFR-008 tracks true scoped sync.
        self.do_commit()?;
        self.finish_scoped_sync()?;
        self.filesystem
            .fsync_stats
            .fsync_do_commit_fallback_count
            .fetch_add(1, Ordering::Relaxed);
        self.record_fsync_stats(started);
        self.record_full_local_placement_ack_receipt(
            LocalAckOperation::FsyncDirectory,
            LocalAckReceiptTarget::inode(attr.inode_id.get()),
            None,
        );
        Ok(())
    }
    /// Sync the extent allocator's in-memory state into FileSystemState so
    /// dirty extent maps are included in the next transaction commit.
    fn sync_extent_allocator_to_state(&mut self) -> Result<()> {
        for inode_id in &self.filesystem.state.dirty_extent_maps.clone() {
            let entries =
                self.filesystem
                    .extent_allocator
                    .lookup_extents(inode_id.get(), 0, u64::MAX);
            let emap =
                tidefs_extent_map::ExtentMap::from_committed_entries(&entries).map_err(|_| {
                    FileSystemError::CorruptState {
                        reason: "live extent entries could not be prepared for commit",
                    }
                })?;
            self.filesystem
                .state
                .extent_maps
                .lock()
                .unwrap()
                .insert(*inode_id, emap);
        }
        Ok(())
    }

    pub(crate) fn do_commit(&mut self) -> Result<()> {
        let mut published = false;
        let result = self.do_commit_inner(&mut published);
        if published && result.is_err() && !self.filesystem.mutation_requires_reopen {
            // The Pool has selected a root. Neither a readback error nor
            // a later failure permits rollback or another live mutation.
            self.arm_mutation_reopen_fence();
        }
        result
    }

    fn do_commit_inner(&mut self, published: &mut bool) -> Result<()> {
        self.ensure_mutation_allowed("commit mounted filesystem state")?;
        #[cfg(not(feature = "data-policy"))]
        if feature_flags_select_data_policy(&self.filesystem.feature_flags) {
            return Err(FileSystemError::Unsupported {
                operation: "commit mounted data-policy feature flags",
                reason: "compression and dedup feature flags require the data-policy feature",
            });
        }
        // Advance the admission tick so dirty-age caps can be enforced
        // against the current commit cycle.
        self.filesystem.write_admission.advance_tick();
        let write_buffers_before = self.filesystem.write_buffers.len();
        self.flush_all_write_buffers()?;
        let flushed_write_buffers = self.filesystem.write_buffers.len() < write_buffers_before;
        // Per #863: clearing the intent log without a state commit is
        // silent data loss — acknowledged intents are dropped without
        // ever being persisted.
        //
        // When the intent log is non-empty, we MUST persist state even
        // when dirty tracking says it's clean — otherwise acknowledged
        // writes are silently dropped.
        let had_intent_log_entries = !self.filesystem.intent_log.is_empty();
        let mut intent_log_requires_commit = false;
        if had_intent_log_entries {
            // Namespace and metadata mutations are already reflected in the
            // live state. Fold only data payloads, and do so through the Pool
            // so the root below can never authorize generation-zero content.
            let committed_root = self.selected_committed_root_summary()?;
            let committed_base = IntentLogRootAnchor::from_committed_root_summary(&committed_root);
            intent_log_requires_commit =
                intent_log_requires_commit_after(&self.filesystem.intent_log, &committed_base);
            replay_live_data_with_pool(
                &self.filesystem.intent_log,
                &mut self.filesystem.state,
                self.store.pool_mut(),
                &committed_base,
            )?;
        }
        let must_persist =
            self.is_state_dirty() || intent_log_requires_commit || flushed_write_buffers;

        // The root ring retains commits, not mutation-count residues. Select
        // the successor publication slot explicitly while leaving filesystem
        // generation owned by logical mutations.
        let transaction_id = if must_persist {
            let previous_root = self.selected_committed_root_summary()?;
            let transaction_floor = self
                .filesystem
                .state
                .snapshots
                .values()
                .filter(|snapshot| snapshot::snapshot_record_retains_data(snapshot))
                .try_fold(
                    self.filesystem.state.generation,
                    |floor, snapshot| -> Result<u64> {
                        let successor = snapshot.root.transaction_id.checked_add(1).ok_or(
                            FileSystemError::CorruptState {
                                reason: "mounted transaction id space is exhausted by retained snapshot roots",
                            },
                        )?;
                        Ok(floor.max(successor))
                    },
                )?;
            Some(next_mounted_commit_transaction_id(
                transaction_floor,
                &previous_root,
            )?)
        } else {
            None
        };

        // COMMIT_GROUP STATE MACHINE: transition phases only when there is real work.
        // No-op commits (clean state + empty intent log) do not advance the commit_group.
        // Seven-step canonical commit ordering:
        //   1. APPEND data records  — intent log handles this
        //   2. FLUSH  data journal  — sync_data below
        //   3. APPEND metadata      — persist_state_with_pool() below
        //   4. APPEND commit record — persist_state_with_pool() below
        //   5. FLUSH  metadata      — sync_all() at end
        //   6. UPDATE checkpoint    — persist_state_with_pool() below
        //   7. FLUSH  system area   — sync_all() at end
        if must_persist {
            if self.filesystem.commit_group.phase == CommitGroupPhase::Open {
                if let Some(trigger) = self.filesystem.commit_group.evaluate_triggers() {
                    check_crash_hook(CrashInjectionPoint::CommitGroupBeforeQuiesce);
                    self.filesystem.commit_group.begin_quiesce(trigger);
                }
                check_crash_hook(CrashInjectionPoint::CommitGroupAfterQuiesce);
            }
            if matches!(
                self.filesystem.commit_group.phase,
                CommitGroupPhase::Quiesce | CommitGroupPhase::Open
            ) {
                check_crash_hook(CrashInjectionPoint::CommitGroupBeforeSync);
                self.filesystem.commit_group.begin_sync();
            }
        }
        if must_persist {
            self.sync_extent_allocator_to_state()?;
            let checkpoint_retirement = checkpoint_retirement_enabled(self.store.pool());
            if !checkpoint_retirement {
                // Leave the compatibility/non-singleton publication order unchanged.
                self.persist_local_reclaim_queue(false)?;
            }
            let transaction_id = transaction_id.ok_or(FileSystemError::CorruptState {
                reason: "mounted commit lost its selected transaction identity",
            })?;
            let retain_reclaim_evidence = canonical_reclaim_evidence_enabled(self.store.pool());
            let publication = match persist_state_with_runtime_at_transaction_and_snapshot_rewrites(
                &mut self.store,
                &self.filesystem.state,
                persistence::TransactionIdentity::VacantRingSuccessor(transaction_id),
                self.filesystem.root_authentication_key,
                &self.filesystem.pending_snapshot_root_rewrites,
                checkpoint_retirement.then_some(&self.filesystem.reclaim_queue),
                checkpoint_retirement.then_some(&mut self.filesystem.publication_chunk_evidence),
                retain_reclaim_evidence,
            ) {
                Ok(publication) => publication,
                Err(error) => {
                    if matches!(&error, FileSystemError::PublishOutcomeUncertain { .. }) {
                        self.arm_mutation_reopen_fence();
                    }
                    return Err(error);
                }
            };
            // The Pool selected this root before returning success. Revoke
            // rollback before the extra filesystem readback can fail.
            *published = true;
            self.discard_mutation_delta();
            self.filesystem.pending_snapshot_root_rewrites.clear();
            check_crash_hook(CrashInjectionPoint::CommitGroupAfterAppendData);
            // Re-verify the stored root commit (#870).
            check_crash_hook(CrashInjectionPoint::CommitGroupBeforeCommit);
            // Persistence already re-read and authenticated the prepared
            // superblock, manifest, and every changed metadata entry before
            // publication. Re-read the canonical typed root after publication
            // without turning each commit into a scrub of every unchanged
            // content object.
            let stored_bytes = self.store.load_dataset_root(
                DatasetId::from_bytes(self.filesystem.mounted_dataset_id),
                DatasetRootKind::Filesystem,
            )?;
            let stored_root = decode_root_commit(&stored_bytes)?;
            if stored_root != publication.root {
                return Err(FileSystemError::CorruptState {
                    reason: "canonical Pool root selected a different filesystem commit",
                });
            }
            check_crash_hook(CrashInjectionPoint::CommitGroupAfterCommit);
            let keyspace = self.object_keyspace();
            self.filesystem.idle_reclaim_evidence.record_sealed_metadata(
                self.store.pool(), keyspace, publication.sealed_metadata,
            );
            self.mark_metalogue_committed(
                publication.root.transaction_id,
                &publication.inode_write_ids,
                &publication.directory_write_ids,
                &publication.extent_map_write_ids,
            )?;
        }
        // Persist quota table alongside committed state
        let keyspace = self.object_keyspace();
        persist_latest_filesystem_table(
            self.store.pool_mut(),
            keyspace.scope(quota_table_object_key()),
            &self.filesystem.state.quota_table.encode(),
        )?;
        // Apply and persist accumulated space delta
        self.commit_space_delta()?;

        // Drain derivative markers only after the canonical state is durable.
        let pending: Vec<u64> = {
            let mut lock = self.filesystem.pending_orphan_deletions.lock().unwrap();
            std::mem::take(&mut *lock)
        };

        if !pending.is_empty() {
            let mut idx = self.filesystem.orphan_index.lock().unwrap();
            for &inode_id_raw in &pending {
                let inode_id = InodeId::new(inode_id_raw);
                // A committed nlink==0 inode may still have live VFS handles.
                // Keep its marker until last close removes the inode. A linked
                // or absent inode makes the derivative marker stale and safe
                // to retire.
                let retain = self
                    .state
                    .inodes
                    .get(&inode_id)
                    .is_some_and(|record| record.nlink == 0);
                if !retain {
                    idx.remove(inode_id_raw);
                }
            }
        }

        // Persist orphan index alongside committed state so that
        // crash recovery can find orphaned inodes on next mount.
        // Commit pending crash-safe inserts/removes before encoding.
        self.filesystem
            .orphan_index
            .lock()
            .unwrap()
            .commit_pending();
        if !self.filesystem.orphan_index.lock().unwrap().is_empty() {
            let encoded = self.filesystem.orphan_index.lock().unwrap().encode_log();
            self.store
                .pool_mut()
                .put(DeviceIoClass::Data, keyspace.orphan_index(), &encoded)?;
        } else {
            // The empty derivative index usually has no object to remove.
            let raw = self.store.pool_mut().raw_primary_store_mut();
            if raw.contains_key(keyspace.orphan_index()) {
                let _ = raw.delete(keyspace.orphan_index());
            }
            // Persist feature flags alongside committed state (Phase 3).
            // Every commit snapshots the current feature flag set so that
            // feature enable/disable mutations survive crashes.
            match self
                .filesystem
                .feature_flags
                .persist_for_dataset(self.store.pool_mut(), self.filesystem.mounted_dataset_id)
            {
                Ok(roots) => {
                    let buf = roots.encode();
                    if let Err(e) = persist_latest_filesystem_table(
                        self.store.pool_mut(),
                        keyspace.feature_flags_roots(),
                        &buf,
                    ) {
                        eprintln!("warning: failed to persist feature flags roots: {e}");
                    }
                }
                Err(e) => {
                    eprintln!("warning: feature flags persist failed: {e}");
                }
            }
        }
        // Only clear the intent log after a successful state persist.
        // Uncommitted entries survive until the next state commit or
        // replay on remount (#862).
        if had_intent_log_entries {
            let result = self
                .filesystem
                .intent_log
                .clear(self.store.pool_mut().raw_primary_store_mut());
            if self.filesystem.intent_log.requires_reopen() {
                self.arm_mutation_reopen_fence();
            }
            result?;
        }
        // Rotate the current segment if rotation thresholds have been
        // exceeded. This provides flush-boundary rotation (#875).
        check_crash_hook(CrashInjectionPoint::CommitGroupBeforeCheckpoint);
        self.store.pool_mut().rotate_if_needed()?;
        // Sync quorum replicas after the primary commits successfully.
        #[cfg(feature = "quorum-write")]
        if let Some(qs) = self.filesystem.quorum_store.as_mut() {
            if let Err(e) = qs.quorum_sync() {
                eprintln!("quorum sync warning: {e}");
            }
        }
        // COMMIT_GROUP STATE MACHINE: complete SYNC only if we transitioned.
        // No-op commits do not advance generation.
        if self.filesystem.commit_group.phase == CommitGroupPhase::Sync {
            let commit_log = self.filesystem.commit_group.complete_sync();
            check_crash_hook(CrashInjectionPoint::CommitGroupAfterCheckpoint);
            // Notify the sync gate that this commit group has been committed.
            // Wakes fsync and syncfs waiters whose durability barrier
            // depends on this TXG.
            self.filesystem
                .sync_gate
                .notify_committed(CommitGroupId(commit_log.commit_group.0));
        }
        check_crash_hook(CrashInjectionPoint::CommitGroupAfterFlush);
        let reclaim_limit = if self.idle_reclaim {
            let capacity = self.store.pool().pool_stats();
            // This is a scheduling threshold, not allocatable-byte credit.
            let under_pressure = capacity.total_capacity_bytes > 0
                && u128::from(capacity.used_bytes) * 100
                    >= u128::from(capacity.total_capacity_bytes) * 85;
            if under_pressure {
                LOCAL_RECLAIM_BATCH
            } else if self.reclaim_queue_depth() >= MOUNTED_RECLAIM_DEBT_THRESHOLD {
                MOUNTED_RECLAIM_COMMIT_SLICE
            } else {
                0
            }
        } else {
            LOCAL_RECLAIM_BATCH
        };
        self.tick_background_services_with_reclaim(reclaim_limit)?;

        // ── Intent log trimming after commit ───────────────────────────
        // Trim flushed entries from the intent log: after a successful
        // COMMIT_GROUP commit, all flushed entries are durably committed and no
        // longer needed for crash replay.  This reclaims memory and
        // reduces byte-pressure.
        {
            let trimmed = self.filesystem.intent_log.trim_flushed()?;
            if trimmed > 0 {
                let stats = self.filesystem.intent_log.space_stats();
                let level = stats.pressure_level.label();
                eprintln!(
                    "intent_log trimmed {} committed entries, used {}/{} bytes, pressure {}",
                    trimmed, stats.log_used_bytes, stats.log_max_bytes, level
                );
            }
        }

        // Every successful commit path above has either published the dirty
        // state or proved that there was no state left to publish.  Keep the
        // deferred-mutation counter aligned with that durable boundary.  In
        // particular, fsync and sync_all call do_commit directly instead of
        // force_commit; leaving their already-committed mutations counted
        // makes device lifecycle preflight permanently treat a clean mounted
        // owner as non-quiescent.
        self.filesystem.uncommitted_mutation_count = 0;

        Ok(())
    }

    /// COMMIT_GROUP maintenance tick: evaluate auto-sync triggers and commit if needed.
    ///
    /// Call this periodically (~every 100ms or at op boundaries) so that
    /// time-based triggers and byte/op thresholds get serviced without waiting
    /// for the next explicit fsync or manual commit.
    ///
    /// Returns true if a commit was performed.
    pub fn commit_group_maintenance_tick(&mut self) -> Result<bool> {
        self.ensure_mutation_allowed("run commit-group maintenance")?;
        let should_commit = match self.filesystem.commit_group.phase {
            CommitGroupPhase::Open => self.filesystem.commit_group.should_quiesce(),
            CommitGroupPhase::Quiesce => {
                self.filesystem.commit_group.quiesce_timed_out()
                    || self.filesystem.commit_group.inflight_writes == 0
            }
            CommitGroupPhase::Sync => false,
        };
        if should_commit {
            self.commit_if_dirty()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn is_state_dirty(&self) -> bool {
        // Delegate to DirtySet for centralised accounting (§4 of #1190).
        if !self.filesystem.dirty_set.is_clean() {
            return true;
        }
        !self.filesystem.state.dirty_content.is_empty()
            || !self.filesystem.state.dirty_inodes.is_empty()
            || !self.filesystem.state.dirty_dirs.is_empty()
    }

    /// Return why the mounted owner cannot be treated as mutation-quiescent.
    ///
    /// A clean shutdown may sync the devices without manufacturing a new
    /// filesystem commit. Repair uses the same boundary so it cannot flush
    /// unrelated mutations merely to manufacture a stable comparison point.
    pub(crate) fn mounted_mutation_quiescence_failure(&self) -> Option<&'static str> {
        if self.is_state_dirty() {
            return Some("mounted filesystem state is dirty");
        }
        if self.filesystem.intent_log.pending_flush_count() != 0 {
            return Some("mounted intent log has unflushed entries");
        }
        if !self.filesystem.intent_log.is_empty() {
            return Some("mounted intent log has uncleared durable entries");
        }
        if self.filesystem.mutation_delta.is_some()
            || self.filesystem.in_transaction
            || self.filesystem.uncommitted_mutation_count != 0
        {
            return Some("mounted mutation state is not quiescent");
        }
        if !self.filesystem.pending_permits.is_empty()
            || !self.filesystem.write_buffers.is_empty()
            || !self.filesystem.buffered_write_base_records.is_empty()
        {
            return Some("mounted writeback state is not quiescent");
        }
        let writeback_ranges_dirty = match self.filesystem.writeback_range_tracker.lock() {
            Ok(tracker) => tracker.dirty_inode_count() != 0,
            Err(_) => return Some("mounted writeback tracker lock is unavailable"),
        };
        if self
            .filesystem
            .dirty_page_tracker
            .borrow()
            .dirty_page_count()
            != 0
            || writeback_ranges_dirty
        {
            return Some("mounted page-cache writeback is not quiescent");
        }
        if self.filesystem.commit_group.phase != CommitGroupPhase::Open
            || self.filesystem.commit_group.inflight_writes != 0
        {
            return Some("mounted commit group is not quiescent");
        }
        if self.filesystem.state.space_accounting.has_pending_delta()
            || self.filesystem.orphan_index.lock().unwrap().has_pending()
        {
            return Some("mounted accounting or orphan publication is pending");
        }
        if !self.filesystem.pending_snapshot_root_rewrites.is_empty() {
            return Some("mounted snapshot root publication is pending");
        }
        None
    }

    fn mark_inode_content_dirty(&mut self, inode_id: InodeId) {
        // Register with sync gate: this inode has dirty data in the current TXG.
        // When the TXG commits, notify_committed will wake any fsync waiter for this inode.
        self.filesystem.sync_gate.register_dirty(
            inode_id.get(),
            CommitGroupId(self.filesystem.commit_group.current_commit_group().0),
        );
        self.filesystem.state.dirty_content.insert(inode_id);
    }

    fn mark_inode_metadata_dirty(&mut self, inode_id: InodeId) {
        // Save the old inode record if a mutation delta is active
        // so we can roll back to it on commit failure.
        if let Some(ref mut delta) = self.filesystem.mutation_delta {
            delta.old_inodes.entry(inode_id).or_insert_with(|| {
                self.filesystem
                    .state
                    .inodes
                    .get(&inode_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        // Newly-created inode: record a sentinel so the
                        // rollback path knows to remove it.
                        InodeRecord {
                            rdev: 0,
                            inode_id,
                            generation: Generation::new(0),
                            facets: NodeKind::File.to_facets(),
                            mode: 0,
                            uid: 0,
                            gid: 0,
                            nlink: 0,
                            size: 0,
                            data_version: 0,
                            metadata_version: 0,
                            posix_time: PosixTimeRecord::now(),
                            xattrs: BTreeMap::new(),
                            dir_storage_kind: 0,
                            xattr_storage_kind: 0,
                            dir_rev: 0,
                            subtree_rev: 0,
                        }
                    })
            });
        }
        self.filesystem.dirty_set.record_metadata_op(inode_id);
        self.filesystem.state.dirty_inodes.insert(inode_id);
    }

    fn mark_dir_dirty(&mut self, inode_id: InodeId) {
        // Save the old directory entries if a mutation delta is active.
        if let Some(ref mut delta) = self.filesystem.mutation_delta {
            delta.old_directories.entry(inode_id).or_insert_with(|| {
                self.filesystem
                    .state
                    .directories
                    .get(&inode_id)
                    .cloned()
                    .unwrap_or_default()
            });
        }
        self.filesystem.dirty_set.record_dir_op(inode_id);
        self.filesystem.state.dirty_dirs.insert(inode_id);
    }

    fn record_mutation_commit_group_write(&mut self, byte_delta: u64) -> bool {
        let accepted = self.filesystem.commit_group.record_write(byte_delta);
        self.filesystem.mutation_recorded_commit_group_write = true;
        accepted
    }
    /// Bump parent directory nlink, mtime, and ctime when a subdirectory
    /// is created or moved in.  Directories start with nlink ≥ 2 (. and ..);
    /// adding a child increments that count.
    fn update_parent_metadata_for_subdir_add(&mut self, parent_id: InodeId, tick: u64) {
        if let Some(parent) =
            std::sync::Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&parent_id)
        {
            parent.nlink = parent.nlink.saturating_add(1);
        }
        self.update_parent_metadata_timestamps(parent_id, tick);
    }

    /// Drop parent directory nlink, mtime, and ctime when a subdirectory
    /// is removed or moved out.  nlink is clamped to ≥ 2 (. and ..).
    fn update_parent_metadata_for_subdir_remove(&mut self, parent_id: InodeId, tick: u64) {
        if let Some(parent) =
            std::sync::Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&parent_id)
        {
            parent.nlink = parent.nlink.saturating_sub(1).max(2);
        }
        self.update_parent_metadata_timestamps(parent_id, tick);
    }

    /// Bump parent directory mtime and ctime for a child file/dir
    /// creation, deletion, or rename without changing nlink.
    fn update_parent_metadata_timestamps(&mut self, parent_id: InodeId, tick: u64) {
        if let Some(parent) =
            std::sync::Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&parent_id)
        {
            let next_time = crate::types::current_posix_time_ns()
                .max(parent.posix_time.mtime_ns.saturating_add(1))
                .max(parent.posix_time.ctime_ns.saturating_add(1));
            parent.posix_time.mtime_ns = next_time;
            parent.posix_time.ctime_ns = next_time;
            parent.metadata_version = tick;
            parent.data_version = tick;
        }
    }

    fn mark_content_clean(&mut self, inode_id: InodeId) {
        self.filesystem.state.dirty_content.remove(&inode_id);
    }
    #[allow(dead_code)]
    // INTENT: kept for planned architecture; callers in test modules or pending wiring into FUSE dispatch
    /// Query whether an inode has dirty content (test-only).
    pub(crate) fn is_inode_content_dirty(&self, inode_id: InodeId) -> bool {
        self.filesystem.state.dirty_content.contains(&inode_id)
    }

    fn mark_metalogue_committed(
        &mut self,
        transaction_id: u64,
        inode_write_ids: &BTreeSet<InodeId>,
        directory_write_ids: &BTreeSet<InodeId>,
        extent_map_write_ids: &[InodeId],
    ) -> Result<()> {
        for &inode_id in inode_write_ids {
            self.filesystem
                .state
                .last_inode_write_tx
                .insert(inode_id, transaction_id);
        }
        for &inode_id in directory_write_ids {
            self.filesystem
                .state
                .last_dir_write_tx
                .insert(inode_id, transaction_id);
        }
        for &inode_id in extent_map_write_ids {
            self.filesystem.state.last_extent_map_write_tx.insert(inode_id, transaction_id);
        }
        self.clear_metalogue_dirty_tracking()
    }

    fn clear_metalogue_dirty_tracking(&mut self) -> Result<()> {
        self.filesystem.state.dirty_content.clear();
        self.filesystem.state.dirty_inodes.clear();
        self.filesystem.state.dirty_dirs.clear();
        self.filesystem.dirty_set.clear();
        self.release_pending_permits()
    }

    fn forget_removed_inode_state(&mut self, inode_id: InodeId) {
        self.filesystem.buffered_space.remove(&inode_id);
        self.snapshot_write_buffers_for_rollback();
        let freed = self
            .write_buffers
            .remove(&inode_id)
            .map(|wb| wb.buffered_bytes() as u64)
            .unwrap_or(0);
        self.filesystem
            .buffered_write_base_records
            .remove(&inode_id);
        self.record_dirty_buffer_discard(freed);
        self.filesystem.state.dirty_content.remove(&inode_id);
        self.filesystem.state.dirty_inodes.remove(&inode_id);
        self.filesystem.state.dirty_extent_maps.remove(&inode_id);
        self.filesystem.state.last_inode_write_tx.remove(&inode_id);
        self.filesystem.state.last_dir_write_tx.remove(&inode_id);
        self.filesystem
            .state
            .last_extent_map_write_tx
            .remove(&inode_id);
        self.filesystem
            .extent_allocator
            .remove_inode(inode_id.get());
        self.filesystem
            .state
            .extent_maps
            .lock()
            .unwrap()
            .remove(&inode_id);
        self.filesystem.state.known_inode_ids.remove(&inode_id);
        #[cfg(feature = "policy-observation")]
        self.filesystem
            .obligation_ledger
            .release_claims_for_inode(inode_id);
        self.filesystem.dirty_set.forget_inode(inode_id);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.page_cache_evict_inode_unchecked(inode_id);
        self.filesystem
            .writeback_range_tracker
            .lock()
            .expect("locked")
            .flush_inode(inode_id);
    }

    fn mark_all_state_dirty(&mut self) {
        for id in self.filesystem.state.inodes.keys() {
            self.filesystem.state.dirty_content.insert(*id);
            self.filesystem.state.dirty_inodes.insert(*id);
        }
        for id in self.filesystem.state.directories.keys() {
            self.filesystem.state.dirty_dirs.insert(*id);
        }
    }

    /// Refuse a mounted mutation after an indeterminate root publication.
    ///
    /// Mutation adapters in other crates must call this before validation or
    /// no-op handling so a fenced instance consistently requires reopen.
    pub fn ensure_mutation_allowed(&self, operation: &'static str) -> Result<()> {
        if self.filesystem.mutation_requires_reopen
            || self.filesystem.intent_log.requires_reopen()
            || self.store.publication_requires_reopen()
            || self.store.pool().requires_receipt_authority_recovery()
        {
            return Err(FileSystemError::MutationRequiresReopen { operation });
        }
        if self.filesystem.replicated_repair_retry_only
            && operation != "repair mounted pool replica"
        {
            return Err(FileSystemError::Unsupported {
                operation,
                reason:
                    "complete or reopen the pending replicated repair before another mounted mutation",
            });
        }
        self.store
            .ensure_external_mutation_authority(operation)
            .map_err(|_| FileSystemError::MutationRequiresReopen { operation })
    }

    pub(crate) fn arm_replicated_repair_retry_only(&mut self) {
        self.filesystem.replicated_repair_retry_only = true;
    }

    pub(crate) fn clear_replicated_repair_retry_only(&mut self) {
        self.filesystem.replicated_repair_retry_only = false;
    }

    /// Attach the renewable deadline of an external clustered writer lease.
    pub fn install_external_mutation_deadline(
        &mut self,
        deadline: ExternalMutationDeadline,
    ) -> Result<()> {
        if !deadline.is_live() {
            return Err(FileSystemError::MutationRequiresReopen {
                operation: "install expired external mutation authority",
            });
        }
        self.ensure_mutation_allowed("install external mutation authority")?;
        self.store
            .install_external_mutation_deadline(deadline)
            .map_err(|_| FileSystemError::MutationRequiresReopen {
                operation: "install external mutation authority",
            })
    }

    /// Synchronously quarantine this live instance after external authority
    /// loss. Only a full Pool/filesystem reopen may clear the fence.
    pub fn fence_external_mutation_authority(&mut self) {
        self.store.fence_external_mutation_authority();
        self.arm_mutation_reopen_fence();
    }

    /// Rebuild mounted admission and statfs authority after a device lifecycle
    /// recovery has reconciled every embedded content receipt generation.
    fn rebuild_capacity_authority_from_committed_content(&mut self) -> Result<()> {
        // Pool lifecycle and repair recovery can replace receipt generations
        // without changing an inode content identity. Do not carry an older
        // authentication result across that authority boundary.
        self.filesystem
            .authenticated_content_allocation_cache
            .invalidate();
        let total_bytes = self.filesystem.allocator_policy.content_capacity_bytes;
        self.filesystem.dataset_capacity = Self::capacity_authority_from_committed_content(
            &self.store,
            total_bytes,
            &mut self.filesystem.state,
        )?;
        Ok(())
    }

    fn capacity_authority_from_committed_content(
        store: &PoolRuntime,
        total_bytes: u64,
        state: &mut FileSystemState,
    ) -> Result<DatasetCapacityProjection> {
        let used_bytes = match committed_extent_data_bytes(state)? {
            Some(bytes) => bytes,
            None => allocation_bytes(&content_allocation_entries_for_state_pool(
                store.pool(),
                state,
            )?)?,
        }
        .min(total_bytes);
        let mut counters = *state.space_accounting.counters();
        if counters.logical_used_bytes < used_bytes {
            counters.logical_used_bytes = used_bytes;
            state.space_accounting =
                SpaceAccounting::new(counters, state.space_accounting.domain_id());
        }
        Ok(DatasetCapacityProjection::from_committed_accounting(
            total_bytes,
            &state.space_accounting,
            StatfsResult::DEFAULT_BLOCK_SIZE as u32,
            0,
        ))
    }

    fn begin_mutation(&mut self, operation: &'static str) -> Result<()> {
        self.ensure_mutation_allowed(operation)?;
        self.filesystem.mutation_recorded_commit_group_write = false;
        if self.filesystem.mutation_delta.is_none() {
            // Snapshot the dirty-page tracker for rollback.
            let old_dirty_pages = self
                .writeback_range_tracker
                .lock()
                .expect("locked")
                .snapshot_ranges();
            self.filesystem.mutation_delta = Some(MutationDelta {
                old_inodes: BTreeMap::new(),
                old_directories: BTreeMap::new(),
                old_snapshots: self.filesystem.state.snapshots.clone(),
                old_lifecycle: self.filesystem.lifecycle.clone(),
                old_generation: self.filesystem.state.generation,
                old_inode_authority: self.filesystem.state.inode_authority,
                old_write_buffers: None,
                old_buffered_write_base_records: self
                    .filesystem
                    .buffered_write_base_records
                    .clone(),
                old_quota_table: self.filesystem.state.quota_table.clone(),
                old_space_accounting: self.filesystem.state.space_accounting.clone(),
                old_dataset_capacity: self.filesystem.dataset_capacity.snapshot_for_rollback(),
                #[cfg(feature = "policy-observation")]
                old_obligation_ledger: self.filesystem.obligation_ledger.clone(),
                old_dirty_pages,
                old_extent_allocator: self.filesystem.extent_allocator.clone(),
                old_reclaim_queue: self.filesystem.reclaim_queue.lock().unwrap().clone(),
                old_deferred_rewrite_trims: self.filesystem.deferred_rewrite_trims.clone(),
                intent_log_seq_at_begin: self.filesystem.intent_log.next_entry_id(),
            });
        }
        Ok(())
    }

    fn snapshot_write_buffers_for_rollback(&mut self) {
        let needs_snapshot = self
            .mutation_delta
            .as_ref()
            .is_some_and(|delta| delta.old_write_buffers.is_none());
        if !needs_snapshot {
            return;
        }
        let snapshot = self.filesystem.write_buffers.clone();
        if let Some(delta) = self.filesystem.mutation_delta.as_mut() {
            delta.old_write_buffers = Some(snapshot);
        }
    }

    fn discard_mutation_delta(&mut self) {
        self.filesystem.mutation_delta = None;
    }

    fn rollback_mutation_delta(&mut self) {
        self.filesystem.inode_cache.borrow_mut().clear();
        self.store.discard_metadata_candidate();
        self.filesystem.pending_snapshot_root_rewrites.clear();
        if let Some(delta) = self.filesystem.mutation_delta.take() {
            // Restore inode/directory/snapshot metadata.
            for (id, inode) in delta.old_inodes {
                if inode.nlink == 0 && inode.metadata_version == 0 {
                    // Newly created inode — remove entirely.
                    Arc::make_mut(&mut self.filesystem.state.inodes).remove(&id);
                    Arc::make_mut(&mut self.filesystem.state.directories).remove(&id);
                    self.filesystem.state.known_inode_ids.remove(&id);
                    // Also remove any write buffer for this inode.
                    self.filesystem.write_buffers.remove(&id);
                } else {
                    Arc::make_mut(&mut self.filesystem.state.inodes).insert(id, inode);
                    self.filesystem.state.known_inode_ids.insert(id);
                    self.filesystem.inode_cache.borrow_mut().invalidate(id);
                }
            }
            for (id, dir) in delta.old_directories {
                if dir.is_empty() && !self.filesystem.state.inodes.contains_key(&id) {
                    Arc::make_mut(&mut self.filesystem.state.directories).remove(&id);
                } else {
                    Arc::make_mut(&mut self.filesystem.state.directories).insert(id, dir);
                }
            }
            self.filesystem.state.snapshots = delta.old_snapshots;
            self.filesystem.lifecycle = delta.old_lifecycle;
            self.filesystem.state.generation = delta.old_generation;
            self.filesystem.state.inode_authority = delta.old_inode_authority;
            self.filesystem
                .state
                .inode_authority
                .advance_next_inode_id(self.filesystem.prepared_inode_live_floor);
            self.filesystem.state.dirty_content.clear();
            self.filesystem.state.dirty_inodes.clear();
            self.filesystem.state.dirty_dirs.clear();
            self.filesystem.dirty_set.clear();
            if let Err(error) = self.release_pending_permits() {
                self.filesystem.mutation_requires_reopen = true;
                eprintln!(
                    "failed to release rolled-back admission permits; reopen required: {error}"
                );
            }

            // Restore side ledgers to pre-transaction state (#5980).
            if let Some(old_write_buffers) = delta.old_write_buffers {
                self.filesystem.write_buffers = old_write_buffers;
            }
            self.filesystem.buffered_write_base_records = delta.old_buffered_write_base_records;
            // Rollback can restore previously staged buffers. Never expose an
            // unreserved restored buffer to a sibling writer.
            self.reconcile_all_buffered_claims();
            self.filesystem.state.quota_table = delta.old_quota_table;
            self.filesystem.state.space_accounting = delta.old_space_accounting;
            self.filesystem
                .dataset_capacity
                .restore_from_snapshot(&delta.old_dataset_capacity);
            #[cfg(feature = "policy-observation")]
            {
                self.filesystem.obligation_ledger = delta.old_obligation_ledger;
            }
            self.filesystem.extent_allocator = delta.old_extent_allocator;
            // Restore dirty-page tracker ranges.
            if let Ok(mut tracker) = self.filesystem.writeback_range_tracker.lock() {
                tracker.restore_ranges(delta.old_dirty_pages);
            }
            *self.filesystem.reclaim_queue.lock().unwrap() = delta.old_reclaim_queue;
            self.filesystem.deferred_rewrite_trims = delta.old_deferred_rewrite_trims;
            // Discard intent-log entries appended during the transaction.
            if self.filesystem.intent_log.next_entry_id() > delta.intent_log_seq_at_begin {
                let _ = self
                    .filesystem
                    .intent_log
                    .clear(self.store.pool_mut().raw_primary_store_mut());
                if self.filesystem.intent_log.requires_reopen() {
                    self.arm_mutation_reopen_fence();
                }
            }
            // Clear the metadata intent-log buffer if present.
            self.filesystem.intent_log_buffer = None;
        }
    }

    fn selected_committed_root_summary(&mut self) -> Result<CommittedRootSummary> {
        let bytes = self.store.load_dataset_root(
            DatasetId::from_bytes(self.filesystem.mounted_dataset_id),
            DatasetRootKind::Filesystem,
        )?;
        let root = decode_root_commit(&bytes)?;
        validate_root_authentication_record(&root, self.filesystem.root_authentication_key)?;
        Ok(root.summary())
    }

    fn selected_current_root_summary(&mut self) -> Result<CommittedRootSummary> {
        let selected = self.selected_committed_root_summary()?;
        if selected.generation != self.filesystem.state.generation {
            return Err(FileSystemError::CorruptState {
                reason: "snapshot source does not match the live filesystem generation",
            });
        }
        Ok(selected)
    }

    fn ensure_inode_capacity_for_new_inode(&self) -> Result<()> {
        let allocated = self.filesystem.state.inodes.len() as u64;
        if allocated >= self.filesystem.allocator_policy.inode_capacity {
            return Err(FileSystemError::NoSpace {
                resource: LocalStorageResource::Inodes,
                requested: allocated.saturating_add(1),
                available: self
                    .allocator_policy
                    .inode_capacity
                    .saturating_sub(allocated),
                capacity: self.filesystem.allocator_policy.inode_capacity,
                allocated,
            });
        }
        Ok(())
    }

    fn ensure_content_capacity_with_planned_inode(
        &mut self,
        replaced_inode: Option<InodeId>,
        planned_entries: BTreeMap<ObjectKey, u64>,
    ) -> Result<()> {
        let keyspace = self.object_keyspace();
        // A pool-backed mount has no independent logical content limit.
        // Its physical admission, quotas and placement still run at their
        // existing boundaries. Authenticate the replaced inode on a cache
        // miss, but do not reconstruct an unrelated whole-tree allocation
        // union merely to compare it to an absent policy limit.
        if self.filesystem.allocator_policy.content_capacity_bytes == u64::MAX {
            if let Some(inode_id) = replaced_inode {
                let record = self.committed_inode_record(inode_id)?;
                if self
                    .filesystem
                    .authenticated_content_allocation_cache
                    .live_entries(&record)
                    .is_none()
                {
                    let entries = content_allocation_entries_for_inode_pool_in_keyspace(
                        self.store.pool(),
                        &record,
                        keyspace,
                    )?;
                    self.filesystem
                        .authenticated_content_allocation_cache
                        .record_live_entries(&record, entries);
                }
            }
            return Ok(());
        }
        let mut current_entries = BTreeMap::new();
        let pool_readable_records: Vec<InodeRecord> = self
            .filesystem
            .state
            .inodes
            .values()
            .filter(|record| record.is_file_like())
            .map(|live_record| {
                // Accepted buffered writes are immediately visible through
                // state.inodes, but their new content identity is not Pool-readable
                // until writeback. Capacity projection and replaced-content
                // validation must therefore use the last materialized record.
                self.filesystem
                    .buffered_write_base_records
                    .get(&live_record.inode_id)
                    .unwrap_or(live_record)
                    .clone()
            })
            .collect();
        let live_inode_ids = pool_readable_records
            .iter()
            .map(|record| record.inode_id)
            .collect();
        self.filesystem
            .authenticated_content_allocation_cache
            .retain_live_inodes(&live_inode_ids);
        for pool_readable_record in pool_readable_records {
            // Replaced content is excluded from the capacity union. Still
            // authenticate a cache miss before superseding it, but do not
            // clone an already-authenticated entry set only to discard it.
            if Some(pool_readable_record.inode_id) == replaced_inode {
                if self
                    .filesystem
                    .authenticated_content_allocation_cache
                    .live_entries(&pool_readable_record)
                    .is_none()
                {
                    let entries = content_allocation_entries_for_inode_pool_in_keyspace(
                        self.store.pool(),
                        &pool_readable_record,
                        keyspace,
                    )?;
                    self.filesystem
                        .authenticated_content_allocation_cache
                        .record_live_entries(&pool_readable_record, entries);
                }
                continue;
            }
            let inode_entries = match self
                .filesystem
                .authenticated_content_allocation_cache
                .live_entries(&pool_readable_record)
                .cloned()
            {
                Some(entries) => entries,
                None => {
                    let entries = content_allocation_entries_for_inode_pool_in_keyspace(
                        self.store.pool(),
                        &pool_readable_record,
                        keyspace,
                    )?;
                    self.filesystem
                        .authenticated_content_allocation_cache
                        .record_live_entries(&pool_readable_record, entries.clone());
                    entries
                }
            };
            merge_allocation_entries(&mut current_entries, inode_entries);
        }
        merge_allocation_entries(
            &mut current_entries,
            planned_entries
                .into_iter()
                .map(|(key, grains)| (keyspace.scope(key), grains))
                .collect(),
        );
        self.ensure_content_capacity_for_current_entries(current_entries)
    }

    /// Return allocation bytes already authenticated for this exact live
    /// content identity, falling back to the strict Pool read on a cache miss.
    ///
    /// Receipt-producing local rewrites record their emitted layout after all
    /// writes succeed. Policy observation can reuse that authority until the
    /// inode's size or data version changes; externally discovered identities
    /// and Pool lifecycle invalidation still take the strict path.
    #[cfg(feature = "policy-observation")]
    fn authenticated_live_content_allocation_bytes(&mut self, record: &InodeRecord) -> Result<u64> {
        if let Some(entries) = self
            .filesystem
            .authenticated_content_allocation_cache
            .live_entries(record)
        {
            return allocation_bytes(entries);
        }

        let entries = content_allocation_entries_for_inode_pool_in_keyspace(
            self.store.pool(),
            record,
            self.object_keyspace(),
        )?;
        let bytes = allocation_bytes(&entries)?;
        self.filesystem
            .authenticated_content_allocation_cache
            .record_live_entries(record, entries);
        Ok(bytes)
    }

    fn ensure_content_capacity_for_current_entries(
        &mut self,
        current_entries: BTreeMap<ObjectKey, u64>,
    ) -> Result<()> {
        let retained_roots = snapshot_retained_roots(&self.filesystem.state);
        let mut reserved_entries = match self
            .filesystem
            .authenticated_content_allocation_cache
            .retained_entries(&retained_roots)
            .cloned()
        {
            Some(entries) => entries,
            None => {
                let entries = protected_committed_content_entries_pool(
                    self.store.pool_mut(),
                    self.filesystem.root_authentication_key,
                    &self.filesystem.state,
                )?;
                self.filesystem
                    .authenticated_content_allocation_cache
                    .record_retained_entries(retained_roots, entries.clone());
                entries
            }
        };
        merge_allocation_entries(&mut reserved_entries, current_entries);
        let allocated = allocation_bytes(&reserved_entries)?;
        if allocated > self.filesystem.allocator_policy.content_capacity_bytes {
            return Err(FileSystemError::NoSpace {
                resource: LocalStorageResource::ContentBytes,
                requested: allocated,
                available: self
                    .allocator_policy
                    .content_capacity_bytes
                    .saturating_sub(allocated),
                capacity: self.filesystem.allocator_policy.content_capacity_bytes,
                allocated,
            });
        }
        Ok(())
    }

    /// Gate a policy-observation build's proposed allocation through its
    /// obligation ledger.
    ///
    /// This is the Design rule Rule 3 scarcity gate: before the allocator
    /// checks physical space, the obligation ledger checks whether the
    /// budget domain has enough free blocks after accounting for current
    /// claims and active reserves. If not, the write is rejected with
    /// ClaimRejected even if physical space is available.
    #[cfg(feature = "policy-observation")]
    fn ensure_obligation_capacity(
        &self,
        budget_domain: &str,
        new_blocks: u64,
        replaced_inode: Option<InodeId>,
    ) -> Result<()> {
        if new_blocks == 0 {
            return Ok(());
        }

        // Compute effective committed blocks: subtract old inode's claims
        // (they will be released on success), then add the new blocks.
        let old_blocks = match replaced_inode {
            Some(id) => self
                .filesystem
                .obligation_ledger
                .reverse_explain_blocks_for_inode(id),
            None => 0,
        };
        let committed_after = self
            .obligation_ledger
            .committed_blocks()
            .saturating_sub(old_blocks)
            .saturating_add(new_blocks);

        if committed_after > self.filesystem.obligation_ledger.total_blocks() {
            return Err(FileSystemError::ClaimRejected {
                budget_domain: budget_domain.to_string(),
                reason:
                    "budget domain exhausted: insufficient free blocks after claims and reserves",
            });
        }
        Ok(())
    }

    fn read_content(&self, inode_id: InodeId, record: &InodeRecord) -> Result<Vec<u8>> {
        if let Some(wb) = self.filesystem.write_buffers.get(&inode_id) {
            let read_len_u64 = wb.max_offset().unwrap_or(0).max(record.size);
            let read_len =
                usize::try_from(read_len_u64).map_err(|_| FileSystemError::SizeOverflow {
                    requested: read_len_u64,
                })?;
            if read_len > 0 {
                if let Some(buffered) =
                    self.read_with_write_buffer_overlay(inode_id, record, 0, read_len)?
                {
                    return Ok(buffered);
                }
            }
        }
        // Return EIO for inodes that have been marked corrupted by repair.
        if self.filesystem.state.corrupted_inodes.contains(&inode_id) {
            return Err(FileSystemError::CorruptContent { inode_id });
        }

        let content_reader = self.mounted_content_reader();
        content_reader.read_all(inode_id, record)
    }

    fn read_content_range(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        if let Some(buffered) =
            self.read_with_write_buffer_overlay(inode_id, record, offset, length)?
        {
            return Ok(buffered);
        }
        if self.filesystem.state.corrupted_inodes.contains(&inode_id) {
            return Err(FileSystemError::CorruptContent { inode_id });
        }

        self.read_committed_content_range(inode_id, record, offset, length)
    }

    fn read_committed_content_range(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
        offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        if length == 0 || offset >= record.size {
            return Ok(Vec::new());
        }

        let length_u64 = u64::try_from(length).map_err(|_| FileSystemError::SizeOverflow {
            requested: u64::MAX,
        })?;
        let available = record.size - offset;
        let clipped_len_u64 = available.min(length_u64);
        let clipped_len =
            usize::try_from(clipped_len_u64).map_err(|_| FileSystemError::SizeOverflow {
                requested: clipped_len_u64,
            })?;
        if offset == 0 && length_u64 >= record.size {
            let content_reader = self.mounted_content_reader();
            return content_reader.read_all(inode_id, record);
        }

        let layout = self.read_committed_content_layout(inode_id, record)?;
        let content_reader = self.mounted_content_reader();
        let bytes = content_reader.read_range(&layout, offset, clipped_len)?;
        Ok(bytes)
    }

    fn read_committed_content_layout(
        &self,
        inode_id: InodeId,
        record: &InodeRecord,
    ) -> Result<ContentLayout> {
        Self::ensure_file_like_content(inode_id, record)?;
        self.mounted_content_reader().read_layout(inode_id, record)
    }

    fn ensure_file_like_content(inode_id: InodeId, record: &InodeRecord) -> Result<()> {
        if !matches!(record.kind(), NodeKind::File | NodeKind::Symlink) {
            return Err(FileSystemError::NotFile {
                path: format!("inode:{}", inode_id.get()),
                kind: record.kind(),
            });
        }
        Ok(())
    }

    fn resolve_parent_and_name(&self, path: &str) -> Result<(InodeId, Vec<u8>)> {
        let mut parts = parse_absolute_path(path)?;
        if parts.is_empty() {
            return Err(FileSystemError::InvalidPath {
                path: path.to_string(),
                reason: "root has no parent component",
            });
        }
        let name = parts.pop().ok_or_else(|| FileSystemError::InvalidPath {
            path: path.to_string(),
            reason: "path is missing a final component",
        })?;
        validate_name(&name)?;
        let parent_id = self.resolve_parts(&parts, path)?;
        let parent = self.inode_record_only(parent_id)?;
        if !parent.is_directory() {
            return Err(FileSystemError::NotDirectory {
                path: render_path(&parts),
            });
        }
        Ok((parent_id, name))
    }

    fn resolve_parts(&self, parts: &[Vec<u8>], full_path: &str) -> Result<InodeId> {
        let mut current = ROOT_INODE_ID;
        for (idx, name) in parts.iter().enumerate() {
            // Live directories are already authoritative. Borrow the single
            // entry instead of cloning an entire cached map per component.
            let next = if let Some(directory) = self.filesystem.state.directories.get(&current) {
                directory.get(name).map(|entry| entry.inode_id)
            } else {
                let prefix = render_path(&parts[..idx]);
                self.with_cold_directory(current, &prefix, |directory| {
                    directory.get(name).map(|entry| entry.inode_id)
                })?
            };
            current = next.ok_or_else(|| FileSystemError::NotFound {
                path: full_path.to_string(),
            })?;
        }
        Ok(current)
    }

    // ── Space accounting ────────────────────────────────────────────

    /// Derive the filesystem dataset capacity projection consumed by its
    /// logical accounting model. This is not the Pool physical view.
    fn derive_dataset_capacity_counters(&self) -> PoolPhysicalCountersV1 {
        let total_bytes = self.filesystem.dataset_capacity.total_bytes();
        let consumed_bytes = self
            .state
            .space_accounting
            .counters()
            .total_consumed_bytes();
        PoolPhysicalCountersV1::mounted_authority_from_capacity(
            total_bytes,
            consumed_bytes,
            StatfsResult::DEFAULT_BLOCK_SIZE,
        )
    }

    /// Apply and persist the accumulated space delta.
    fn commit_space_delta(&mut self) -> Result<()> {
        let phys = self.derive_dataset_capacity_counters();
        if !self.filesystem.state.space_accounting.has_pending_delta() {
            self.filesystem
                .dataset_capacity
                .refresh_committed_accounting_after_commit(
                    &self.filesystem.state.space_accounting,
                    phys,
                );
            return Ok(());
        }
        self.filesystem
            .state
            .space_accounting
            .commit_pending(phys)
            .map_err(|_e| FileSystemError::CorruptState {
                reason: "space accounting delta application failed",
            })?;
        // Persist space counters alongside committed state
        let counters = self.filesystem.state.space_accounting.counters();
        let bytes = encode_space_counters(counters);
        let space_counters_key = self.object_keyspace().space_counters();
        self.store
            .pool_mut()
            .put(DeviceIoClass::Data, space_counters_key, &bytes)?;

        // Bridge to the store-layer SpaceBook so per-dataset usage
        // counters are persisted through the segment write pipeline
        // on the next sync_all() barrier.
        self.store
            .pool_mut()
            .raw_primary_store_mut()
            .sync_dataset_counters(
                self.filesystem.mounted_dataset_id,
                counters.logical_used_bytes,
                counters.reserved_bytes,
            );

        let refreshed_phys = self.derive_dataset_capacity_counters();
        self.filesystem
            .dataset_capacity
            .refresh_committed_accounting_after_commit(
                &self.filesystem.state.space_accounting,
                refreshed_phys,
            );

        Ok(())
    }

    /// Return the current dataset space counters (logical used, reserved,
    /// orphan, pinned snapshot bytes).  Updated atomically on commit.
    #[must_use]
    pub fn space_counters(&self) -> DatasetSpaceCountersV1 {
        *self.filesystem.state.space_accounting.counters()
    }

    // These chains are only used by QuotaTable; dataset-wide admission and
    // accounting do not depend on them.
    fn quota_ancestor_chain_for_parts(&self, parts: &[Vec<u8>]) -> Vec<InodeId> {
        if self.filesystem.state.quota_table.is_empty() {
            return Vec::new();
        }
        let mut ancestors = vec![ROOT_INODE_ID];
        let mut current = ROOT_INODE_ID;
        for name in parts {
            let dir = match self.filesystem.state.directories.get(&current) {
                Some(d) => d,
                None => return ancestors,
            };
            let entry = match dir.get(name) {
                Some(e) => e,
                None => return ancestors,
            };
            current = entry.inode_id;
            ancestors.push(current);
        }
        ancestors
    }

    fn quota_ancestors_for_parent(&self, parent_id: InodeId) -> Vec<InodeId> {
        if self.filesystem.state.quota_table.is_empty() {
            return Vec::new();
        }
        let mut ancestors = vec![ROOT_INODE_ID];
        for (&dir_id, directory) in self.filesystem.state.directories.iter() {
            for entry in directory.values() {
                if entry.inode_id == parent_id {
                    let mut current = dir_id;
                    ancestors.push(current);
                    for (&d2, dir2) in self.filesystem.state.directories.iter() {
                        for e2 in dir2.values() {
                            if e2.inode_id == current {
                                current = d2;
                                ancestors.push(current);
                            }
                        }
                    }
                    return ancestors;
                }
            }
        }
        ancestors
    }

    fn quota_ancestors_for_inode(&self, inode_id: InodeId) -> Vec<InodeId> {
        if self.filesystem.state.quota_table.is_empty() {
            return Vec::new();
        }
        for (&parent_id, directory) in self.filesystem.state.directories.iter() {
            if directory.values().any(|entry| entry.inode_id == inode_id) {
                let mut ancestors = self.quota_ancestors_for_parent(parent_id);
                if !ancestors.contains(&parent_id) {
                    ancestors.push(parent_id);
                }
                return ancestors;
            }
        }
        // Unnamed and open-unlinked inodes remain charged to the mounted
        // dataset root while no directory lineage exists.
        vec![ROOT_INODE_ID]
    }

    fn pool_free_bytes_for_quota(&self) -> u64 {
        self.store
            .physical_capacity()
            .map(|physical| {
                self.filesystem
                    .dataset_capacity
                    .free_bytes()
                    .min(physical.available_bytes)
            })
            .unwrap_or(0)
    }

    fn inode(&self, inode_id: InodeId) -> Result<InodeRecord> {
        // 1. Check ARC metadata cache.
        if let Some(cached) = self.filesystem.inode_cache.borrow_mut().get(inode_id) {
            return Ok(self.adjust_for_write_buffer(inode_id, cached.inode.clone()));
        }
        // 2. Check in-memory BTreeMap (holds inodes loaded during writes).
        if let Some(inode) = self.filesystem.state.inodes.get(&inode_id) {
            let record = inode.clone();
            // The resident namespace already owns the child map. Admitting
            // inode metadata must not clone or weigh that entire directory.
            self.filesystem.inode_cache.borrow_mut().insert(
                inode_id,
                CachedInode {
                    inode: record.clone(),
                    directory: None,
                },
            );
            return Ok(self.adjust_for_write_buffer(inode_id, record));
        }
        let cached = self.load_cold_inode(inode_id)?;
        let record = cached.inode.clone();
        self.filesystem.inode_cache.borrow_mut().insert(inode_id, cached);
        Ok(self.adjust_for_write_buffer(inode_id, record))
    }

    fn load_cold_inode(&self, inode_id: InodeId) -> Result<CachedInode> {
        if !self.filesystem.state.known_inode_ids.contains(&inode_id) && inode_id != ROOT_INODE_ID {
            return Err(FileSystemError::CorruptState {
                reason: "inode id is missing from the inode table",
            });
        }
        let key = self.object_keyspace().inode(inode_id);
        let bytes = self.store.pool().raw_primary_store().get(key)?.ok_or(
            FileSystemError::CorruptState {
                reason: "known inode id references a missing inode object in store",
            },
        )?;
        let inode = decode_inode(&bytes)?;
        if inode.inode_id != inode_id {
            return Err(FileSystemError::CorruptState {
                reason: "inode object id does not match requested id",
            });
        }
        let directory = if inode.carries_child_namespace() {
            let dir_key = self.object_keyspace().directory(inode_id);
            let dir_bytes = self.store.pool().primary_store().get(dir_key)?.ok_or(
                FileSystemError::CorruptState {
                    reason: "directory inode is missing its directory object in store",
                },
            )?;
            Some(decode_directory(&dir_bytes)?)
        } else {
            None
        };
        Ok(CachedInode { inode, directory })
    }

    /// Return only inode metadata without admitting a directory listing into the
    /// inode cache. Create-family parent checks need xattrs and type bits, not a
    /// clone of every child in a hot directory.
    fn inode_record_only(&self, inode_id: InodeId) -> Result<InodeRecord> {
        if let Some(inode) = self.filesystem.state.inodes.get(&inode_id) {
            return Ok(self.adjust_for_write_buffer(inode_id, inode.clone()));
        }
        if !self.filesystem.state.known_inode_ids.contains(&inode_id) && inode_id != ROOT_INODE_ID {
            return Err(FileSystemError::CorruptState {
                reason: "inode id is missing from the inode table",
            });
        }
        let fallback = self.mounted_metadata_fallback_authority();
        debug_assert_eq!(
            fallback.transform_mode(),
            MountedMetadataFallbackTransformMode::RawMetadataOnlyNoDeviceTransforms,
        );
        let bytes = fallback
            .read_inode_bytes(inode_id)?
            .ok_or(FileSystemError::CorruptState {
                reason: "known inode id references a missing inode object in store",
            })?;
        let inode = decode_inode(&bytes)?;
        if inode.inode_id != inode_id {
            return Err(FileSystemError::CorruptState {
                reason: "inode object id does not match requested id",
            });
        }
        Ok(self.adjust_for_write_buffer(inode_id, inode))
    }

    /// Adjust the inode size to account for buffered writes that
    /// have not been committed yet, so getattr/stat returns the
    /// post-write file size immediately.
    fn adjust_for_write_buffer(&self, inode_id: InodeId, mut record: InodeRecord) -> InodeRecord {
        if let Some(wb) = self.filesystem.write_buffers.get(&inode_id) {
            if let Some(mo) = wb.max_offset() {
                if mo > record.size {
                    record.size = mo;
                }
            }
        }
        record
    }

    fn directory(
        &self,
        inode_id: InodeId,
        path: &str,
    ) -> Result<BTreeMap<Vec<u8>, NamespaceEntry>> {
        if let Some(directory) = self.filesystem.state.directories.get(&inode_id) {
            return Ok(directory.clone());
        }
        self.with_cold_directory(inode_id, path, BTreeMap::clone)
    }

    fn with_cold_directory<T>(
        &self,
        inode_id: InodeId,
        path: &str,
        f: impl FnOnce(&BTreeMap<Vec<u8>, NamespaceEntry>) -> T,
    ) -> Result<T> {
        if let Some(directory) = self
            .filesystem
            .inode_cache
            .borrow_mut()
            .get(inode_id)
            .and_then(|cached| cached.directory.as_ref())
        {
            return Ok(f(directory));
        }
        // A live inode does not grant authority to reload a removed directory
        // from the member. Callers have already checked the live directory map.
        if self.filesystem.state.inodes.contains_key(&inode_id) {
            return Err(FileSystemError::NotDirectory {
                path: path.to_string(),
            });
        }
        let cached = self.load_cold_inode(inode_id)?;
        let directory = cached.directory.as_ref().ok_or_else(|| FileSystemError::NotDirectory {
            path: path.to_string(),
        })?;
        // Serving the decoded directory does not require retaining it.
        let result = f(directory);
        self.filesystem.inode_cache.borrow_mut().insert(inode_id, cached);
        Ok(result)
    }
    #[allow(dead_code)]
    // INTENT: kept for planned architecture; callers in test modules or pending wiring into FUSE dispatch
    /// Ensure an inode and its directory (if any) are loaded into the in-memory
    /// BTreeMaps for mutation. Called from &mut self paths before modifying state.
    fn ensure_inode_loaded_for_write(&mut self, inode_id: InodeId) -> Result<()> {
        if self.filesystem.state.inodes.contains_key(&inode_id) {
            return Ok(());
        }
        if !self.filesystem.state.known_inode_ids.contains(&inode_id) && inode_id != ROOT_INODE_ID {
            return Err(FileSystemError::CorruptState {
                reason: "inode id is missing from the inode table",
            });
        }
        let fallback = self.mounted_metadata_fallback_authority();
        debug_assert_eq!(
            fallback.transform_mode(),
            MountedMetadataFallbackTransformMode::RawMetadataOnlyNoDeviceTransforms,
        );
        let bytes = fallback
            .read_inode_bytes(inode_id)?
            .ok_or(FileSystemError::CorruptState {
                reason: "known inode id references a missing inode object in store",
            })?;
        let inode = decode_inode(&bytes)?;
        if inode.inode_id != inode_id {
            return Err(FileSystemError::CorruptState {
                reason: "inode object id does not match requested id",
            });
        }
        if inode.carries_child_namespace() {
            let dir_bytes =
                fallback
                    .read_directory_bytes(inode_id)?
                    .ok_or(FileSystemError::CorruptState {
                        reason: "directory inode is missing its directory object in store",
                    })?;
            let directory = decode_directory(&dir_bytes)?;
            Arc::make_mut(&mut self.filesystem.state.directories).insert(inode_id, directory);
        }
        Arc::make_mut(&mut self.filesystem.state.inodes).insert(inode_id, inode);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        Ok(())
    }

    fn insert_directory_entry(
        &mut self,
        parent_id: InodeId,
        name: Vec<u8>,
        entry: NamespaceEntry,
        tick: u64,
    ) -> Result<()> {
        let directory = Arc::make_mut(&mut self.filesystem.state.directories)
            .get_mut(&parent_id)
            .ok_or(FileSystemError::CorruptState {
                reason: "parent directory object is missing",
            })?;
        directory.insert(name.clone(), entry.clone());
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(parent_id);
        if let Some(parent) = Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&parent_id) {
            parent.size = directory.len() as u64;
            parent.metadata_version = tick;
            parent.data_version = tick;
            parent.dir_rev = parent.dir_rev.saturating_add(1);
            let rev = parent.dir_rev;
            self.filesystem
                .state
                .change_streams
                .entry(parent_id)
                .or_default()
                .insert(
                    rev,
                    DirChangeRecord::Add {
                        name: name.clone(),
                        inode_id: entry.inode_id,
                        facets: entry.facets,
                    },
                );
        }
        Ok(())
    }

    fn remove_directory_entry(&mut self, parent_id: InodeId, name: &[u8], tick: u64) -> Result<()> {
        let directory = Arc::make_mut(&mut self.filesystem.state.directories)
            .get_mut(&parent_id)
            .ok_or(FileSystemError::CorruptState {
                reason: "parent directory object is missing",
            })?;
        let removed_id = directory.remove(name).map(|e| e.inode_id);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(parent_id);
        if let Some(parent) = Arc::make_mut(&mut self.filesystem.state.inodes).get_mut(&parent_id) {
            parent.size = directory.len() as u64;
            parent.metadata_version = tick;
            parent.data_version = tick;
            parent.dir_rev = parent.dir_rev.saturating_add(1);
            let rev = parent.dir_rev;
            if let Some(inode_id) = removed_id {
                self.filesystem
                    .state
                    .change_streams
                    .entry(parent_id)
                    .or_default()
                    .insert(
                        rev,
                        DirChangeRecord::Remove {
                            name: name.to_vec(),
                            inode_id,
                        },
                    );
            }
        }
        Ok(())
    }

    fn allocate_inode_id(&mut self) -> InodeId {
        self.filesystem.state.allocate_inode_id()
    }

    fn bump_generation(&mut self) -> u64 {
        self.filesystem.state.generation =
            self.filesystem.state.generation.saturating_add(1).max(1);
        self.filesystem.state.generation
    }

    /// Return directory mutation records since a given `dir_rev` (exclusive).
    ///
    /// Returns a sorted list of `(dir_rev, DirChangeRecord)` pairs for every
    /// change whose `dir_rev > since_rev`, plus the current `dir_rev` of the
    /// directory (which the caller can cache for the next incremental refresh).
    ///
    /// If the directory has been rolled back or the change-stream buffer has
    /// been pruned beyond `since_rev`, returns `None` signalling that a full
    /// rebuild is required.
    pub fn get_dir_changes_since(
        &self,
        dir_inode_id: InodeId,
        since_rev: u64,
    ) -> Option<(Vec<(u64, DirChangeRecord)>, u64)> {
        let inodes = &self.filesystem.state.inodes;
        let parent = inodes.get(&dir_inode_id)?;
        if !parent.is_directory() {
            return None;
        }
        let current_rev = parent.dir_rev;
        // If the caller is already up to date, return empty list
        if since_rev >= current_rev {
            return Some((Vec::new(), current_rev));
        }
        // If since_rev is before what we have tracked, signal full rebuild
        let streams = self.filesystem.state.change_streams.get(&dir_inode_id)?;
        let first_tracked = streams.keys().next().copied().unwrap_or(current_rev);
        if since_rev < first_tracked.saturating_sub(1) && !streams.is_empty() {
            return None;
        }
        let mut changes: Vec<(u64, DirChangeRecord)> = streams
            .range((since_rev + 1)..=current_rev)
            .map(|(rev, rec)| (*rev, rec.clone()))
            .collect();
        changes.sort_by_key(|(rev, _)| *rev);
        Some((changes, current_rev))
    }
    // ── Timestamp maintenance ─────────────────────────────────────────

    pub(crate) fn advance_subtree_revision(record: &mut InodeRecord) {
        record.subtree_rev = record.subtree_rev.saturating_add(1).max(1);
    }

    fn timestamp_update_advances_subtree_revision(
        update: tidefs_inode_attributes::timestamp::TimestampUpdate,
    ) -> bool {
        matches!(
            update,
            tidefs_inode_attributes::timestamp::TimestampUpdate::Write
                | tidefs_inode_attributes::timestamp::TimestampUpdate::Truncate
                | tidefs_inode_attributes::timestamp::TimestampUpdate::MetadataChange
        )
    }

    /// Apply POSIX timestamp transition rules to the committed inode
    /// record for `inode_id`.
    ///
    /// `update` selects the rule (read → atime, write/truncate → mtime+ctime,
    /// metadata → ctime).  `policy` controls atime suppression (relatime,
    /// noatime, strictatime).  The current wall clock is captured inside
    /// the method and applied through the tick mechanism.
    pub fn apply_timestamp_update(
        &mut self,
        inode_id: InodeId,
        update: tidefs_inode_attributes::timestamp::TimestampUpdate,
        policy: tidefs_inode_attributes::timestamp::TimestampPolicy,
    ) -> Result<()> {
        self.ensure_mutation_allowed("update inode timestamp")?;
        if !self.filesystem.state.inodes.contains_key(&inode_id) {
            if !self.filesystem.state.known_inode_ids.contains(&inode_id)
                && inode_id != ROOT_INODE_ID
            {
                return Ok(());
            }
            self.ensure_inode_loaded_for_write(inode_id)?;
        }
        let record = self.filesystem.state.inodes.get(&inode_id).cloned();
        let record = match record {
            Some(r) => r,
            None => return Ok(()),
        };

        let mut posix = record.to_inode_attr().posix;
        let changed =
            tidefs_inode_attributes::timestamp::apply_timestamp_rules(update, &mut posix, policy);

        if !changed {
            return Ok(());
        }

        self.begin_mutation("update inode timestamp")?;
        let mut updated = record.clone();
        updated.posix_time = crate::types::PosixTimeRecord::new(
            posix.atime_ns,
            posix.mtime_ns,
            posix.ctime_ns,
            posix.btime_ns,
        );
        updated.metadata_version = updated
            .metadata_version
            .max(self.filesystem.state.generation);
        if Self::timestamp_update_advances_subtree_revision(update) {
            Self::advance_subtree_revision(&mut updated);
        }

        self.mark_inode_metadata_dirty(inode_id);
        Arc::<BTreeMap<InodeId, InodeRecord>>::make_mut(&mut self.filesystem.state.inodes)
            .insert(inode_id, updated);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        self.commit_mutation(()).map(|_| ())
    }

    pub(crate) fn apply_deferred_timestamp_update(
        &mut self,
        inode_id: InodeId,
        update: tidefs_inode_attributes::timestamp::TimestampUpdate,
        policy: tidefs_inode_attributes::timestamp::TimestampPolicy,
    ) -> Result<()> {
        self.ensure_mutation_allowed("apply deferred mounted timestamp update")?;
        if !self.filesystem.state.inodes.contains_key(&inode_id) {
            if !self.filesystem.state.known_inode_ids.contains(&inode_id)
                && inode_id != ROOT_INODE_ID
            {
                return Ok(());
            }
            self.ensure_inode_loaded_for_write(inode_id)?;
        }
        let record = self.filesystem.state.inodes.get(&inode_id).cloned();
        let record = match record {
            Some(r) => r,
            None => return Ok(()),
        };

        let mut posix = record.to_inode_attr().posix;
        let changed =
            tidefs_inode_attributes::timestamp::apply_timestamp_rules(update, &mut posix, policy);

        if !changed {
            return Ok(());
        }

        let mut updated = record;
        updated.posix_time = crate::types::PosixTimeRecord::new(
            posix.atime_ns,
            posix.mtime_ns,
            posix.ctime_ns,
            posix.btime_ns,
        );
        updated.metadata_version = updated
            .metadata_version
            .max(self.filesystem.state.generation);
        if Self::timestamp_update_advances_subtree_revision(update) {
            Self::advance_subtree_revision(&mut updated);
        }

        self.mark_inode_metadata_dirty(inode_id);
        Arc::<BTreeMap<InodeId, InodeRecord>>::make_mut(&mut self.filesystem.state.inodes)
            .insert(inode_id, updated);
        self.filesystem
            .inode_cache
            .borrow_mut()
            .invalidate(inode_id);
        Ok(())
    }

    /// Trim (DISCARD/UNMAP) explicit byte ranges on pool devices that
    /// support discard operations.
    ///
    /// Each `TrimRequest` specifies a contiguous `(offset, length)` byte
    /// range to be discarded at the backing storage layer. The ranges are
    /// dispatched to every discard-capable device in the pool. The returned
    /// count is the total number of bytes successfully trimmed.
    ///
    /// This is the public entry point for explicit TRIM operations (e.g.,
    /// from a future background `fstrim` service). Callers that already
    /// have block-level free-range knowledge (from
    /// [`tidefs_block_allocator::BlockAllocator::free_ranges`]) can pass
    /// the resulting `TrimRequest` values directly.
    ///
    /// Returns 0 when no device in the pool supports discard.
    pub fn trim_blocks(&mut self, ranges: &[TrimRequest]) -> Result<u64> {
        self.ensure_mutation_allowed("discard pool device ranges")?;
        let raw: Vec<(u64, u64)> = ranges.iter().map(|r| (r.offset, r.length)).collect();
        Ok(self.store.pool_mut().discard_ranges(&raw))
    }
}
impl Drop for PoolDatasetOwner {
    fn drop(&mut self) {
        let _released_locks = self.release_all_locks_for_mount();

        // Stop background services first so they release shared locks
        // (orphan_index, reclaim_queue, etc.) before do_commit needs them.
        self.stop_background_scheduler();

        if !self.recovery_policy.allows_any_mutation() {
            return;
        }
        // An uncertain final-root publication quarantines this mount all the
        // way through Drop. A best-effort commit or raw store sync here would
        // silently bypass the reopen boundary and could select a different
        // durable outcome than recovery.
        if self
            .ensure_mutation_allowed("final mounted filesystem commit")
            .is_err()
        {
            return;
        }

        // Best-effort: commit dirty state and sync backing store.
        // Errors are logged but not propagated — Drop cannot fail.
        //
        // catch_unwind guards against panics that would abort the process
        // (destructors must not panic). Poisoned internal mutexes or
        // unexpected I/O failures are caught and logged.
        let commit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Err(e) = self.do_commit() {
                eprintln!("[tidefs-local-filesystem] Drop::do_commit failed: {e}");
            }
        }));
        // The commit itself can fence this owner after a partial write. Do
        // not cross another barrier after a fence or a panic during commit.
        if commit.is_err()
            || self
                .ensure_mutation_allowed("final mounted store sync")
                .is_err()
        {
            return;
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Err(e) = self.store.pool_mut().sync_all() {
                eprintln!("[tidefs-local-filesystem] Drop::store.sync_all failed: {e}");
            }
        }));
    }
}

pub(crate) fn is_skippable_store_error(err: &StoreError) -> bool {
    matches!(
        err,
        StoreError::ChecksumMismatch { .. }
            | StoreError::CorruptHeader { .. }
            | StoreError::ProductionIntegrityMismatch { .. }
            | StoreError::UnknownRecordKind { .. }
    )
}

pub(crate) fn is_skippable_recovery_error(err: &FileSystemError) -> bool {
    match err {
        FileSystemError::Decode { .. }
        | FileSystemError::CorruptState { .. }
        | FileSystemError::InvalidName { .. } => true,
        FileSystemError::Store(store_err) => is_skippable_store_error(store_err),
        _ => false,
    }
}

/// Human-preferred spelling for filesystem errors.
pub type FilesystemError = FileSystemError;
/// Human-preferred spelling for filesystem stats.
pub type FilesystemStats = FileSystemStats;
/// Local filesystem options are currently Local Object Store options.
pub type FilesystemOptions = StoreOptions;

// TURN5_HUMAN_LOCAL_FILESYSTEM_ALIASES
/// Human-named module for the local filesystem MVP slice.
///
/// Prefer this namespace for examples that exercise the userspace filesystem
/// directly. It exposes the implemented filesystem engine, storage options,
/// permissions constants, recovery helpers, snapshot helpers, and VFS boundary
/// records through readable names.
///
/// # Example
///
/// ```rust
/// use std::time::{SystemTime, UNIX_EPOCH};
///
/// use tidefs_local_filesystem::human::local_filesystem::{
///     PoolDatasetOwner, RootAuthenticationKey, StoreOptions, DEFAULT_DIRECTORY_PERMISSIONS,
///     DEFAULT_FILE_PERMISSIONS,
/// };
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
/// let root = std::env::temp_dir().join(format!("tidefs-local-filesystem-doc-{unique}"));
/// let _ = std::fs::remove_dir_all(&root);
///
/// let root_key = RootAuthenticationKey::demo_key();
/// let mut filesystem = PoolDatasetOwner::open_with_root_authentication_key(
///     &root,
///     StoreOptions::test_fast(),
///     root_key,
/// )?;
///
/// filesystem.create_dir("/notes", DEFAULT_DIRECTORY_PERMISSIONS)?;
/// filesystem.create_file("/notes/today.txt", DEFAULT_FILE_PERMISSIONS)?;
/// filesystem.write_file("/notes/today.txt", 0, b"document the real API")?;
///
/// assert_eq!(
///     filesystem.read_file("/notes/today.txt")?,
///     b"document the real API".to_vec()
/// );
/// assert_eq!(filesystem.stat("/notes/today.txt")?.size, 21);
/// assert_eq!(filesystem.list_dir("/notes")?.len(), 1);
/// filesystem.sync_all()?;
/// drop(filesystem);
///
/// let reopened = PoolDatasetOwner::open_with_root_authentication_key(
///     &root,
///     StoreOptions::test_fast(),
///     root_key,
/// )?;
/// assert_eq!(
///     reopened.read_file("/notes/today.txt")?,
///     b"document the real API".to_vec()
/// );
/// drop(reopened);
///
/// let _ = std::fs::remove_dir_all(&root);
/// # Ok(())
/// # }
/// ```
pub mod local_filesystem {
    pub const FAMILY_NAME: &str = "Local Filesystem";
    pub const ROLE: &str = "durable inode, directory, file-content, link, symlink, unlink, rename, truncate, root-slot commits, automatic previous-or-new recovery, and reopen harness over the Local Object Store";

    #[cfg(feature = "policy-observation")]
    pub use crate::CLAIM_LEDGER_SPEC;
    pub use crate::{
        audit_recovery, audit_recovery_with_root_authentication_key,
        content_chunk_object_key_for_version, content_object_key_for_version, directory_object_key,
        inode_object_key, inspect_filesystem_content_objects,
        inspect_filesystem_content_objects_with_root_authentication_key,
        intent_log_sync_write_latency_cases, no_production_fsck_failure_model_cases,
        page_cache_writeback_mmap_acceptance_cases, plan_root_retention,
        plan_root_retention_with_root_authentication_key, posix_subset_entries,
        root_slot_object_key, run_crash_recovery_matrix,
        run_crash_recovery_matrix_with_root_authentication_key, transaction_directory_object_key,
        transaction_inode_object_key, transaction_manifest_object_key,
        transaction_superblock_object_key, verify_online,
        verify_online_with_root_authentication_key, CommittedRootSummary, CrashInjectionBoundary,
        CrashRecoveryCaseReport, CrashRecoveryExpectation, CrashRecoveryExplicitErrorReport,
        CrashRecoveryMatrixReport, CrashRecoveryObservedOutcome, FileSystemError, FileSystemStatfs,
        FileSystemStats, FilesystemCommitBoundary, FilesystemContentInspectionReport,
        FilesystemContentObjectKind, FilesystemContentObjectRef, FilesystemError,
        FilesystemOptions, FilesystemStats, InodeRecord, IntentLogLatencyClass,
        IntentLogReplyState, IntentLogSyncWriteLatencyCase, LocalFileSystem,
        LocalStorageAllocatorPolicy, LocalStorageAllocatorReport, LocalStorageResource,
        MountInvariantReport, NamespaceEntry, NoProductionFsckFailureClass,
        NoProductionFsckFailureModelCase, OnlineVerifierIssue, OnlineVerifierIssueKind,
        OnlineVerifierIssueSeverity, OnlineVerifierOutcome, OnlineVerifierReport,
        OnlineVerifierRootReport, PageCacheCoherencyClass, PageCacheVisibilityState,
        PageCacheWritebackMmapCase, PoolDatasetOwner, PosixSubsetEntry, PosixSupport, PosixTopic,
        RecoveryAuditOutcome, RecoveryAuditReport, RecoveryProbeOutcome, RecoveryProbeReport,
        RootAuthenticationCode, RootAuthenticationDigest, RootAuthenticationKey,
        RootAuthenticationRecord, RootRetentionDebt, RootRetentionPlan, RootRetentionPolicy,
        SafeReclamationReport, SnapshotRollbackReport, SnapshotSummary, TransactionManifestEntry,
        TransactionManifestObjectRole, DEFAULT_DIRECTORY_PERMISSIONS, DEFAULT_FILE_PERMISSIONS,
        DEFAULT_LOCAL_FILESYSTEM_CONTENT_CAPACITY_BYTES, DEFAULT_LOCAL_FILESYSTEM_INODE_CAPACITY,
        DEFAULT_RETAINED_COMMITTED_ROOTS, DEFAULT_SYMLINK_PERMISSIONS,
        FILESYSTEM_CONTENT_CHUNK_SIZE, FILESYSTEM_CONTENT_OBJECT_PREFIX,
        FILESYSTEM_DIRECTORY_OBJECT_PREFIX, FILESYSTEM_FORMAT_VERSION,
        FILESYSTEM_INODE_OBJECT_PREFIX, FILESYSTEM_ROOT_OBJECT_PREFIX, FILESYSTEM_ROOT_SLOT_COUNT,
        FILESYSTEM_TRANSACTION_OBJECT_PREFIX, FORMAL_NO_PRODUCTION_FSCK_FAILURE_MODEL,
        INTENT_LOG_SYNC_WRITE_LATENCY_CASES, INTENT_LOG_SYNC_WRITE_LATENCY_POLICY_VERSION,
        INTENT_LOG_SYNC_WRITE_LATENCY_SPEC, LOCAL_SNAPSHOT_ROLLBACK_SPEC,
        LOCAL_STORAGE_ALLOCATOR_GRAIN_BYTES, LOCAL_STORAGE_ALLOCATOR_SPEC, MAX_NAME_BYTES,
        MINIMUM_SAFE_RETAINED_ROOTS, MOUNT_INVARIANT_GATE_IS_NOT_FSCK,
        NO_PRODUCTION_FSCK_FAILURE_MODEL_CASES, ONLINE_VERIFIER_IS_NOT_FSCK, ONLINE_VERIFIER_SPEC,
        PAGE_CACHE_WRITEBACK_MMAP_ACCEPTANCE_CASES, PAGE_CACHE_WRITEBACK_MMAP_POLICY_VERSION,
        PAGE_CACHE_WRITEBACK_MMAP_SPEC, PATH_MAX_BYTES, POSIX_SUBSET_ENTRIES,
        POSIX_SUBSET_POLICY_VERSION, POSIX_SUBSET_SPEC, PRODUCTION_RECOVERY_DOCTRINE,
        RECOVERY_AUDIT_IS_NOT_FSCK, RETENTION_RECLAMATION_IS_NOT_FSCK,
        ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID, ROOT_AUTHENTICATION_CODE_LEN,
        ROOT_AUTHENTICATION_DIGEST_LEN, ROOT_AUTHENTICATION_ENV_VAR, ROOT_AUTHENTICATION_KEY_LEN,
        ROOT_AUTHENTICATION_MAGIC_ASCII, ROOT_AUTHENTICATION_MAGIC_BYTES,
        ROOT_AUTHENTICATION_POLICY_EPOCH, ROOT_AUTHENTICATION_RECORD_VERSION,
        ROOT_AUTHENTICATION_SPEC, ROOT_PATH, SAFE_LOCAL_RECLAMATION_GC_SPEC,
        SNAPSHOT_CATALOG_MAGIC_ASCII, SNAPSHOT_CATALOG_MAGIC_BYTES,
    };
    #[cfg(feature = "replication-io")]
    pub use crate::{
        ChangedObjectRecord, ChangedRecordExport, ChangedRecordImportReport,
        ChangedRecordObjectRole, ChangedRecordRoot, SEND_RECEIVE_CHANGED_RECORD_SPEC,
        SEND_RECEIVE_STREAM_MAGIC_ASCII, SEND_RECEIVE_STREAM_MAGIC_BYTES,
        SEND_RECEIVE_STREAM_VERSION,
    };
    pub use tidefs_local_object_store::{
        device_layout::DeviceMediaClass, CompressionAlgorithm, CompressionConfig, EncryptionConfig,
        IoClass, ObjectKey, ObjectLocation, StoreEncryptionKey, StoreOptions,
    };
    pub use tidefs_types_vfs_core::{
        Errno, Generation, InodeAttr, InodeId, NodeKind, SetAttr, ROOT_INODE_ID,
    };
    pub use tidefs_types_vfs_owned::DirEntry as OwnedDirEntry;
}

/// Human alias namespace. Prefer `human::local_filesystem::*` in new examples.
pub mod human {
    /// Local filesystem API with human-readable import paths.
    ///
    /// This module is an alias of [`crate::local_filesystem`].
    pub mod local_filesystem {
        pub use crate::local_filesystem::*;
    }
}

#[cfg(test)]
mod fallocate_tests;
#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod write_dispatch_tests;

#[cfg(test)]
mod mutation_reopen_fence_tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn mounted_close_commits_dirty_state_and_fences_late_mutation() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut fs = LocalFileSystem::open(root.path()).expect("open filesystem");
        fs.set_auto_commit(false).expect("disable auto commit");
        fs.create_file("/closed.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/closed.txt", 0, b"durable close")
            .expect("stage file data");

        fs.close_mounted().expect("close mounted owner");
        assert!(matches!(
            fs.create_file("/late.txt", DEFAULT_FILE_PERMISSIONS),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        drop(fs);

        let reopened = LocalFileSystem::open(root.path()).expect("reopen filesystem");
        assert_eq!(
            reopened.read_file("/closed.txt").expect("read closed file"),
            b"durable close"
        );
        assert!(reopened.lookup("/late.txt").is_err());
    }

    #[test]
    fn refused_write_admission_commit_keeps_acknowledged_group() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = LocalFileSystem::open(root.path()).unwrap();
        let file = fs.create_file("/file", 0o640).unwrap().inode_id;
        fs.sync_all().unwrap();
        fs.set_auto_commit(false).unwrap();
        fs.set_write_buffer_flush_threshold_bytes(1 << 20).unwrap();
        fs.filesystem.write_admission = LocalWriteAdmission::new(
            crate::admission::LocalAdmissionConfig::new(4096, 128, 128, 2),
        )
        .unwrap();
        let before = fs.selected_committed_root_summary().unwrap();
        let prior = fs.create_dir("/acknowledged", 0o750).unwrap();
        let first = vec![0x4d; 4096];
        fs.write_file("/file", 0, &first).unwrap();
        assert!(fs.filesystem.pending_permits.contains_key(&file));

        // The next byte exceeds the dirty budget. Refuse publication of
        // the older group without letting the new write enter that group.
        fs.store.pool_mut().set_low_watermark_bytes(u64::MAX);
        assert!(matches!(
            fs.write_file("/file", 4096, b"!"),
            Err(FileSystemError::Store(StoreError::NoSpace))
        ));
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
        assert_eq!(fs.lookup("/acknowledged").unwrap(), prior.inode_id);
        assert_eq!(fs.read_file("/file").unwrap(), first);
        assert!(fs.filesystem.pending_permits.contains_key(&file));

        fs.store.pool_mut().set_low_watermark_bytes(0);
        fs.write_file("/file", 4096, b"!").unwrap();
        fs.close_mounted().unwrap();
        drop(fs);
        let fs = LocalFileSystem::open(root.path()).unwrap();
        let reopened = fs.stat("/acknowledged").unwrap();
        assert_eq!(reopened.inode_id, prior.inode_id);
        assert_eq!(reopened.mode, prior.mode);
        let mut expected = first;
        expected.push(b'!');
        assert_eq!(fs.read_file("/file").unwrap(), expected);
    }

    #[test]
    fn namespace_admission_drains_only_owned_deferred_work() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = LocalFileSystem::open(root.path()).unwrap();
        let target = fs.create_file("/placeholder", 0).unwrap().inode_id;
        let dirty = fs
            .create_file("/dirty", DEFAULT_FILE_PERMISSIONS)
            .unwrap()
            .inode_id;
        fs.fsync_all().unwrap();
        fs.set_auto_commit(false).unwrap();
        fs.filesystem.write_admission = LocalWriteAdmission::new(
            crate::admission::LocalAdmissionConfig::new(1 << 20, 128, 128, 1),
        )
        .unwrap();
        let before = fs.selected_committed_root_summary().unwrap();
        // If there is no own pending group, a filled ledger cannot be drained.
        let foreign_to_group = fs.admit_namespace_mutation().unwrap();
        assert!(matches!(
            fs.unlink("/placeholder"),
            Err(FileSystemError::DirtyAdmissionRejected { .. })
        ));
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
        fs.release_metadata_admission_permit(foreign_to_group)
            .unwrap();

        fs.begin_transaction().unwrap();
        fs.write_file("/dirty", 0, b"explicit transaction").unwrap();
        assert_eq!(fs.filesystem.pending_permits.len(), 1);
        assert!(matches!(
            fs.unlink("/placeholder"),
            Err(FileSystemError::DirtyAdmissionRejected { .. })
        ));
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
        assert_eq!(fs.lookup("/placeholder").unwrap(), target);
        fs.rollback_transaction().unwrap();
        assert!(fs.filesystem.pending_permits.is_empty());

        let payload = vec![0x4d; 4096];
        fs.set_write_buffer_flush_threshold_bytes(1 << 20).unwrap();
        fs.write_file("/dirty", 0, &payload).unwrap();
        assert_eq!(fs.filesystem.pending_permits.len(), 1);
        fs.store.pool_mut().set_low_watermark_bytes(u64::MAX);
        assert!(matches!(
            fs.unlink("/placeholder"),
            Err(FileSystemError::Store(StoreError::NoSpace))
        ));
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
        assert_eq!(fs.lookup("/placeholder").unwrap(), target);
        assert_eq!(fs.inode(target).unwrap().nlink, 1);
        assert_eq!(fs.read_file("/dirty").unwrap(), payload);
        assert!(fs.filesystem.pending_permits.contains_key(&dirty));

        fs.store.pool_mut().set_low_watermark_bytes(0);
        fs.unlink("/placeholder").unwrap();
        assert!(matches!(
            fs.lookup("/placeholder"),
            Err(FileSystemError::NotFound { .. })
        ));
        assert!(fs.filesystem.pending_permits.is_empty());
        assert_eq!(fs.filesystem.write_admission.usage().outstanding_permits, 0);
        assert_ne!(fs.selected_committed_root_summary().unwrap(), before);
        fs.close_mounted().unwrap();
        drop(fs);
        let fs = LocalFileSystem::open(root.path()).unwrap();
        assert_eq!(fs.read_file("/dirty").unwrap(), payload);
        assert!(matches!(
            fs.lookup("/placeholder"),
            Err(FileSystemError::NotFound { .. })
        ));
    }

    #[cfg(not(feature = "policy-observation"))]
    #[test]
    fn grouped_writeback_refusal_preserves_both_overlays_until_exact_retry() {
        let root = tempfile::tempdir().unwrap();
        let members = [root.path().join("member.img")];
        std::fs::File::create(&members[0])
            .unwrap()
            .set_len(2 << 30)
            .unwrap();
        let open = || {
            LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
                root.path().join("pool"),
                LocalFileSystemOpenConfig {
                    options: StoreOptions::default(),
                    allocator_policy: LocalStorageAllocatorPolicy::pool_backed(),
                    root_authentication_key: RootAuthenticationKey::demo_key(),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: Some(&members),
                },
            )
            .unwrap()
        };
        let mut fs = open();
        let guard = b"previously committed guard";
        fs.create_file("/guard", DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.write_file("/guard", 0, guard).unwrap();
        fs.fsync_all().unwrap();
        fs.set_auto_commit(false).unwrap();
        fs.set_write_buffer_flush_threshold_bytes(2 << 20).unwrap();
        let first = fs.create_file("/first", DEFAULT_FILE_PERMISSIONS).unwrap();
        let second = fs.create_file("/second", DEFAULT_FILE_PERMISSIONS).unwrap();
        let expected = [
            b"first distinct write".as_slice(),
            b"second has different bytes".as_slice(),
        ];
        for (path, bytes) in ["/first", "/second"].into_iter().zip(expected) {
            fs.write_file(path, 0, bytes).unwrap();
        }
        let ids = [first.inode_id, second.inode_id];
        let claim_sizes = ids.map(|id| fs.buffered_space[&id].claim.reserved_bytes());
        assert!(claim_sizes.iter().all(|&bytes| bytes > 0));
        let root_before = fs.selected_committed_root_summary().unwrap();
        fs.store.pool_mut().set_low_watermark_bytes(u64::MAX);
        assert!(matches!(
            fs.materialize_small_file_group(&ids),
            Err(FileSystemError::Store(StoreError::NoSpace))
        ));
        assert_eq!(fs.selected_committed_root_summary().unwrap(), root_before);
        assert!(ids.iter().all(|id| fs.write_buffers.contains_key(id)
            && fs.buffered_write_base_records.contains_key(id)));
        assert_eq!(ids.map(|id| fs.buffered_space[&id].claim.reserved_bytes()), claim_sizes);
        for (path, bytes) in ["/first", "/second"].into_iter().zip(expected) {
            assert_eq!(fs.read_file(path).unwrap(), bytes);
        }
        fs.store.pool_mut().set_low_watermark_bytes(0);
        assert_eq!(fs.materialize_small_file_group(&ids).unwrap(), 2);
        assert!(ids.iter().all(|id| !fs.write_buffers.contains_key(id)
            && !fs.buffered_write_base_records.contains_key(id)));
        assert_eq!(fs.selected_committed_root_summary().unwrap(), root_before);
        assert!(ids.iter().all(|id| !fs.buffered_space.contains_key(id)));
        fs.fsync_directory("/").unwrap();
        fs.close_mounted().unwrap();
        drop(fs);
        let reopened = open();
        assert_eq!(reopened.read_file("/guard").unwrap(), guard);
        for (path, bytes) in ["/first", "/second"].into_iter().zip(expected) {
            assert_eq!(reopened.read_file(path).unwrap(), bytes);
        }
    }

    #[test]
    fn mounted_writeback_capacity_refusal_keeps_accepted_inodes_for_exact_retry() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut fs = LocalFileSystem::open(root.path()).expect("open filesystem");
        fs.create_file("/guard", DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.write_file("/guard", 0, b"already durable").unwrap();
        fs.fsync_all().unwrap();
        fs.set_auto_commit(false).unwrap();
        fs.set_write_buffer_flush_threshold_bytes(2 << 20).unwrap();
        let first = fs.create_file("/first", DEFAULT_FILE_PERMISSIONS).unwrap();
        fs.write_file("/first", 0, b"earlier accepted data")
            .unwrap();
        let second = fs.create_file("/second", DEFAULT_FILE_PERMISSIONS).unwrap();
        let bytes = vec![0x4d; 1 << 20];
        let accepted = fs.write_file("/second", 0, &bytes).unwrap();
        let before = fs.selected_committed_root_summary().unwrap();

        fs.store.pool_mut().set_low_watermark_bytes(u64::MAX);
        assert!(matches!(
            fs.sync_inode(second.inode_id),
            Err(FileSystemError::Store(StoreError::NoSpace))
        ));
        assert_eq!(fs.selected_committed_root_summary().unwrap(), before);
        assert_eq!(
            fs.inode(second.inode_id).unwrap().data_version,
            accepted.data_version
        );
        assert_eq!(fs.read_file("/second").unwrap(), bytes);
        assert_eq!(
            fs.inode(first.inode_id).unwrap().size,
            b"earlier accepted data".len() as u64
        );
        assert_eq!(fs.read_file("/first").unwrap(), b"earlier accepted data");
        assert_eq!(fs.read_file("/guard").unwrap(), b"already durable");
        assert!(matches!(
            fs.flush_write_buffer(second.inode_id),
            Err(FileSystemError::Store(StoreError::NoSpace))
        ));

        fs.store.pool_mut().set_low_watermark_bytes(0);
        fs.close_mounted()
            .expect("close commits accepted writes after retry");
        drop(fs);
        let reopened = LocalFileSystem::open(root.path()).unwrap();
        assert_eq!(reopened.read_file("/guard").unwrap(), b"already durable");
        assert_eq!(
            reopened.read_file("/first").unwrap(),
            b"earlier accepted data"
        );
        assert_eq!(reopened.read_file("/second").unwrap(), bytes);
        assert_eq!(
            reopened.inode(second.inode_id).unwrap().data_version,
            accepted.data_version
        );
    }

    #[test]
    fn external_mutation_deadline_fences_the_existing_local_gate() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut fs = LocalFileSystem::open(root.path()).expect("open filesystem");
        let deadline =
            ExternalMutationDeadline::new_until(Instant::now() + Duration::from_secs(60));
        fs.install_external_mutation_deadline(deadline.clone())
            .expect("install live external authority");

        fs.create_file("/before-fence", DEFAULT_FILE_PERMISSIONS)
            .expect("mutation should pass with live authority");
        deadline.fence();

        assert!(matches!(
            fs.create_file("/after-fence", DEFAULT_FILE_PERMISSIONS),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(fs.lookup("/after-fence").is_err());
    }

    #[test]
    fn direct_policy_and_cache_gateways_cannot_mutate_after_fence_arming() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut fs = LocalFileSystem::open(root.path()).expect("open filesystem");
        assert!(
            fs.background_scheduler.is_some(),
            "open should start the scheduler exercised by this regression"
        );

        let buffered = fs
            .create_file("/buffered.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create buffered file");
        let empty_dir = fs
            .create_dir("/empty", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create empty directory");
        fs.set_auto_commit(false)
            .expect("disable auto-commit for buffered overwrite");
        fs.write_file("/buffered.txt", 0, b"before")
            .expect("stage first buffered range");
        assert!(
            fs.write_buffer_uncovered_ranges(buffered.inode_id, 0, 6)
                .is_empty(),
            "the fenced overwrite must be fully covered by existing dirty bytes"
        );
        let timestamp_record_before = fs
            .state
            .inodes
            .get(&buffered.inode_id)
            .expect("buffered inode exists")
            .clone();
        let original_dataset_id = fs.mounted_dataset_id();
        let original_auto_commit = fs.auto_commit;
        let original_write_buffer_config = fs.write_buffer_config.clone();
        let old_tracker = fs
            .clone_writeback_range_tracker()
            .expect("clone tracker before fence");
        old_tracker
            .lock()
            .expect("old tracker")
            .mark_dirty(InodeId::new(7001), 0, 4096);
        fs.setlk(buffered.inode_id, LockRange::write(0, 16, 7001))
            .expect("acquire advisory lock before fence");

        fs.arm_mutation_reopen_fence();

        assert!(
            fs.background_scheduler.is_none(),
            "fence arming must synchronously quiesce the scheduler"
        );
        old_tracker
            .lock()
            .expect("detached old tracker")
            .mark_dirty(InodeId::new(7002), 0, 4096);
        let live_tracker = fs.writeback_range_tracker().lock().expect("live tracker");
        assert!(!live_tracker.is_dirty(InodeId::new(7001)));
        assert!(!live_tracker.is_dirty(InodeId::new(7002)));
        drop(live_tracker);
        assert!(matches!(
            fs.clone_writeback_range_tracker(),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));

        assert!(matches!(
            fs.write_file("/buffered.txt", 0, b"after!"),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.write_file_ranges_direct("/missing", Vec::new()),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert_eq!(
            fs.read_file("/buffered.txt")
                .expect("read unchanged buffered overlay"),
            b"before"
        );

        assert!(matches!(
            fs.apply_deferred_timestamp_update(
                buffered.inode_id,
                tidefs_inode_attributes::timestamp::TimestampUpdate::Write,
                tidefs_inode_attributes::timestamp::TimestampPolicy::Strictatime,
            ),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert_eq!(
            fs.filesystem
                .state
                .inodes
                .get(&buffered.inode_id)
                .expect("buffered inode remains present"),
            &timestamp_record_before
        );

        assert!(matches!(
            fs.apply_timestamp_update(
                buffered.inode_id,
                tidefs_inode_attributes::timestamp::TimestampUpdate::Read,
                tidefs_inode_attributes::timestamp::TimestampPolicy::Noatime,
            ),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.truncate_file("/buffered.txt", 6),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.fallocate_file("/buffered.txt", 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.fallocate_keep_size("/buffered.txt", 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.reserve_unwritten("/buffered.txt", 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.free_extent_range(buffered.inode_id, 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.punch_hole("/buffered.txt", 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.zero_range("/buffered.txt", 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.collapse_range("/buffered.txt", 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.insert_range("/buffered.txt", 0, 0),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.remove_dir_child_by_inode(ROOT_INODE_ID, b"empty", "/empty"),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert_eq!(
            fs.lookup("/empty").expect("fenced rmdir leaves entry"),
            empty_dir.inode_id
        );
        assert!(matches!(
            fs.renameat2(
                "/buffered.txt",
                "/buffered.txt",
                crate::namespace::rename::RenameAt2Flags::EMPTY,
            ),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.unlink("/missing"),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.reflink_inode_content(InodeId::new(u64::MAX), InodeId::new(u64::MAX - 1)),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.set_xattr("/missing", b"", b"", i32::MAX),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.set_xattr_by_inode(InodeId::new(u64::MAX), b"", b"", i32::MAX),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.remove_xattr("/missing", b""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.remove_xattr_by_inode(InodeId::new(u64::MAX), b""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.create_snapshot(""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.delete_snapshot(""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.create_clone("", ""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.delete_clone(""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.promote_clone(""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.create_bookmark("", ""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.delete_bookmark(""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.hold_snapshot(""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.release_snapshot(""),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.prune_snapshots(crate::snapshot::SnapshotRetentionPolicy::keep_all()),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        #[cfg(feature = "replication-io")]
        {
            let vfssend2_mutation =
                tidefs_send_stream::SnapshotMutation::delete([0; 16], Vec::<u8>::new());
            assert!(matches!(
                fs.apply_vfssend2_snapshot_mutation(&vfssend2_mutation),
                Err(FileSystemError::MutationRequiresReopen { .. })
            ));
            assert!(matches!(
                fs.export_changed_records(),
                Err(FileSystemError::MutationRequiresReopen { .. })
            ));
            assert!(matches!(
                crate::vfssend2_bridge::receive_vfssend2_snapshot_mutations(&mut fs, b""),
                Err(FileSystemError::MutationRequiresReopen { .. })
            ));
        }
        assert!(matches!(
            fs.cleanup_orphans(),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.setlk(buffered.inode_id, LockRange::write(32, 16, 7002)),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.lock_wait_acquire(
                buffered.inode_id,
                LockRange::write(64, 16, 7002),
                Some(Duration::ZERO),
            ),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        fs.setlk(buffered.inode_id, LockRange::unlock(0, 16, 7001))
            .expect("unlock remains available after fence");
        assert_eq!(
            fs.lock_inode_count(),
            0,
            "unlock cleanup must release the pre-fence lock"
        );

        assert!(matches!(
            fs.set_mounted_dataset_id([0xA5; 16]),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert_eq!(fs.mounted_dataset_id(), original_dataset_id);

        assert!(matches!(
            fs.set_auto_commit(!original_auto_commit),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert_eq!(fs.auto_commit, original_auto_commit);

        assert!(matches!(
            fs.set_write_buffer_flush_threshold_bytes(
                original_write_buffer_config
                    .flush_threshold_bytes
                    .saturating_add(1)
            ),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert_eq!(
            fs.write_buffer_config.flush_threshold_bytes,
            original_write_buffer_config.flush_threshold_bytes
        );

        let page_cache_called = Cell::new(false);
        assert!(matches!(
            fs.with_page_cache_mut(|_| page_cache_called.set(true)),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(!page_cache_called.get());

        let dirty_tracker_called = Cell::new(false);
        assert!(matches!(
            fs.with_dirty_page_tracker_mut(|_| dirty_tracker_called.set(true)),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(!dirty_tracker_called.get());
    }
}

#[cfg(test)]
mod orphan_index_integration_tests {
    use super::*;

    fn make_test_fs(dir_name: &str) -> Result<(std::path::PathBuf, LocalFileSystem)> {
        let root = std::env::temp_dir().join(dir_name);
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        let fs = LocalFileSystem::open(&root)?;
        Ok((root, fs))
    }

    fn assert_parent_metadata_time_advanced(
        before: crate::types::PosixTimeRecord,
        after: crate::types::PosixTimeRecord,
        operation: &str,
    ) {
        assert!(
            after.mtime_ns > before.mtime_ns,
            "{operation} must advance parent directory mtime: before={} after={}",
            before.mtime_ns,
            after.mtime_ns
        );
        assert!(
            after.ctime_ns > before.ctime_ns,
            "{operation} must advance parent directory ctime: before={} after={}",
            before.ctime_ns,
            after.ctime_ns
        );
    }

    #[test]
    fn bridge_dir_entry_updates_parent_link_count_and_parent_lookup() {
        let (_root, mut fs) = make_test_fs("lf_bridge_dir_parent").expect("open");
        let child = fs.next_inode_id();
        let child_record = InodeRecord {
            dir_storage_kind: 0,
            inode_id: child,
            facets: NodeKind::Dir.to_facets(),
            mode: tidefs_types_vfs_core::S_IFDIR | 0o755,
            uid: 0,
            gid: 0,
            size: 0,
            nlink: 2,
            data_version: 1,
            metadata_version: 1,
            posix_time: crate::types::PosixTimeRecord::now(),
            generation: Generation(1),
            xattr_storage_kind: 0,
            xattrs: std::collections::BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
            rdev: 0,
        };
        fs.insert_inode_at(child, child_record)
            .expect("insert child inode");
        fs.init_dir_by_inode(child).expect("init child dir");

        let before = fs.get_inode_by_id(ROOT_INODE_ID).unwrap().nlink;
        fs.insert_dir_entry(
            ROOT_INODE_ID,
            b"child".to_vec(),
            NamespaceEntry {
                name: b"child".to_vec(),
                inode_id: child,
                generation: Generation(1),
                facets: NodeKind::Dir.to_facets(),
                mode: tidefs_types_vfs_core::S_IFDIR | 0o755,
            },
        )
        .expect("insert child dir");

        assert_eq!(fs.parent_dir_for_inode(child), Some(ROOT_INODE_ID));
        assert_eq!(fs.get_inode_by_id(ROOT_INODE_ID).unwrap().nlink, before + 1);

        fs.remove_dir_entry(ROOT_INODE_ID, b"child")
            .expect("remove child dir");
        assert_eq!(fs.parent_dir_for_inode(child), None);
        assert_eq!(fs.get_inode_by_id(ROOT_INODE_ID).unwrap().nlink, before);
    }

    #[test]
    fn orphan_index_starts_empty() {
        let (_root, fs) = make_test_fs("oi_test_empty").expect("open");
        assert!(fs.orphan_index.lock().unwrap().is_empty());
        assert_eq!(fs.orphan_index.lock().unwrap().len(), 0);
    }

    #[test]
    fn closed_last_link_unlink_does_not_leave_an_orphan() {
        let (_root, mut fs) = make_test_fs("oi_test_unlink").expect("open");
        fs.stop_background_scheduler();
        fs.create_file("/orphan_test_file", 0o644)
            .expect("create_file");
        fs.set_auto_commit(false).unwrap();
        fs.unlink("/orphan_test_file").expect("unlink");
        assert!(fs.orphan_index.lock().unwrap().is_empty());
        assert!(fs.reclaim_queue_depth() > 0);
        fs.do_commit().unwrap();
        assert!(!fs
            .store
            .pool()
            .raw_primary_store()
            .contains_key(fs.object_keyspace().orphan_index()));
    }

    #[test]
    fn link_file_removes_orphan_on_transition() {
        let (_root, mut fs) = make_test_fs("oi_test_link").expect("open");
        fs.create_file("/file_a", 0o644).expect("create_file");
        fs.link_file("/file_a", "/file_b").expect("link_file");
        fs.unlink("/file_b").expect("unlink");
        assert!(
            fs.orphan_index.lock().unwrap().is_empty(),
            "nlink still 1, no orphan"
        );
        fs.unlink("/file_a").expect("unlink");
        assert!(fs.orphan_index.lock().unwrap().is_empty());
    }

    #[test]
    fn orphan_index_validate_structural() {
        let (_root, mut fs) = make_test_fs("oi_test_validate").expect("open");
        fs.stop_background_scheduler();
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.set_max_uncommitted_mutations(200)
            .expect("test setup mutation must be admitted");
        for i in 0..100u64 {
            let path = format!("/file_{i}");
            fs.create_file(&path, 0o644).expect("create_file");
            fs.unlink_child_retaining_inode(ROOT_INODE_ID, &path.as_bytes()[1..], &path)
                .expect("unlink with an open reference");
        }
        assert_eq!(fs.orphan_index.lock().unwrap().len(), 100);
        assert!(
            fs.orphan_index.lock().unwrap().validate().is_ok(),
            "B+tree structure should remain valid"
        );
    }

    #[cfg(test)]
    mod background_scheduler_integration_tests {
        use super::*;

        #[test]
        fn scheduler_is_initialized_on_open() {
            let root = std::env::temp_dir().join("bs_test_init");
            if root.exists() {
                let _ = std::fs::remove_dir_all(&root);
            }
            let fs = LocalFileSystem::open(&root).expect("open");
            assert!(
                fs.background_scheduler.is_some(),
                "background scheduler runtime should be started on open"
            );
        }

        #[test]
        #[cfg(feature = "data-policy")]
        fn online_defrag_stats_are_exposed_on_open() {
            let root = std::env::temp_dir().join("bs_test_online_defrag_stats");
            if root.exists() {
                let _ = std::fs::remove_dir_all(&root);
            }
            let fs = LocalFileSystem::open(&root).expect("open");
            assert_eq!(fs.online_defrag_stats(), Some(DefragStats::default()));
        }

        #[test]
        #[cfg(feature = "data-policy")]
        fn online_defrag_scheduler_tick_scans_shared_extent_map_and_stats() {
            let inode = InodeId::new(42);
            let mut extent_map = tidefs_extent_map::ExtentMap::new();
            extent_map.allocate(0, 4096).expect("first extent");
            extent_map.allocate(8192, 4096).expect("second extent");

            let extent_maps = Arc::new(Mutex::new(BTreeMap::from([(inode, extent_map)])));
            let stats = Arc::new(Mutex::new(DefragStats::default()));
            let store = FilesystemExtentMapStore::new(Arc::clone(&extent_maps));
            let defrag_svc = OnlineDefragService::new(JobId(200), Box::new(store), 4096)
                .with_stats_sink(Arc::clone(&stats));

            let mut scheduler = BackgroundScheduler::new(ServiceBudget::UNBOUNDED);
            scheduler
                .register_incremental_job("online-defrag", defrag_svc)
                .expect("register online defrag");

            for total in [1, 2] {
                let report = scheduler.run_cycle();
                assert_eq!(report.per_service.len(), 1);
                assert_eq!(report.per_service[0].0, "online-defrag");
                assert_eq!(report.per_service[0].1.items_consumed, 1);
                assert_eq!(stats.lock().unwrap().inodes_scanned, total);
            }

            let entries_after = extent_maps
                .lock()
                .unwrap()
                .get(&inode)
                .expect("extent map")
                .lookup_range(0, 12288)
                .expect("lookup scanned extents");
            assert_eq!(
                entries_after.len(),
                2,
                "non-contiguous extents should remain separate"
            );

            let stats = stats.lock().unwrap().clone();
            assert_eq!(stats.inodes_scanned, 2);
            assert_eq!(stats.inodes_defragmented, 0);
            assert_eq!(stats.extents_before, 4);
            assert_eq!(stats.extents_after, 4);
        }

        #[test]
        #[cfg(feature = "data-policy")]
        fn online_defrag_adapter_uses_extent_map_file_size() {
            let inode = InodeId::new(43);
            let mut extent_map = tidefs_extent_map::ExtentMap::new();
            extent_map.allocate(4096, 4096).expect("extent");
            let extent_maps = Arc::new(Mutex::new(BTreeMap::from([(inode, extent_map)])));
            let store = FilesystemExtentMapStore::new(Arc::clone(&extent_maps));

            let loaded = tidefs_online_defrag::ExtentMapStore::load_extent_map(&store, inode.get())
                .expect("load extent map");

            assert_eq!(loaded.header.file_size, 8192);
        }

        #[test]
        fn tick_background_services_runs_with_no_services() {
            let root = std::env::temp_dir().join("bs_test_tick_empty");
            if root.exists() {
                let _ = std::fs::remove_dir_all(&root);
            }
            let mut fs = LocalFileSystem::open(&root).expect("open");
            // Should not panic when no services are registered.
            fs.tick_background_services()
                .expect("tick background services");
        }

        #[test]
        fn tick_background_services_no_panic_after_operations() {
            let root = std::env::temp_dir().join("bs_test_tick_after_ops");
            if root.exists() {
                let _ = std::fs::remove_dir_all(&root);
            }
            let mut fs = LocalFileSystem::open(&root).expect("open");
            fs.create_file("/test", 0o644).expect("create_file");
            fs.tick_background_services()
                .expect("tick background services");
        }
    }

    #[cfg(feature = "data-policy")]
    fn dedup_reclaim_fixture(
        name: &str,
    ) -> (
        std::path::PathBuf,
        LocalFileSystem,
        ObjectKey,
        ObjectKey,
        ContentFingerprint,
        u64,
    ) {
        let (root, mut fs) = make_test_fs(name).expect("open");
        fs.stop_background_scheduler();
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.set_dedup_enabled(true)
            .expect("test setup mutation must be admitted");
        fs.create_file("/dedup.bin", DEFAULT_FILE_PERMISSIONS)
            .expect("create dedup file");
        let payload = vec![0x5a; content_chunk_size() as usize];
        fs.write_file("/dedup.bin", 0, &payload)
            .expect("write dedup file");
        fs.sync_all().expect("commit dedup file");

        let record = fs.stat("/dedup.bin").expect("stat dedup file");
        let layout = MountedContentReadAuthority::new(fs.store.pool())
            .read_layout(record.inode_id, &record)
            .expect("read dedup content layout");
        let ContentLayout::Chunked(manifest) = layout else {
            panic!("chunk-sized dedup file must use a chunk manifest");
        };
        let chunk_ref = manifest
            .chunks
            .iter()
            .find(|chunk_ref| !chunk_ref.is_hole())
            .expect("dedup content chunk");
        let redirect_key = content_chunk_object_key_for_version(
            record.inode_id,
            chunk_ref.data_version,
            chunk_ref.chunk_index,
        );
        let (redirect, _receipt) = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, redirect_key)
            .expect("strict redirect read")
            .expect("dedup redirect exists");
        let canonical_key = decode_dedup_redirect(&redirect).expect("decode dedup redirect");
        let (canonical_payload, _receipt) = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, canonical_key)
            .expect("strict canonical read")
            .expect("dedup canonical exists");
        let canonical_chunk =
            decode_content_chunk(&canonical_payload).expect("decode dedup canonical chunk");
        let fingerprint = compute_content_fingerprint(&canonical_chunk.bytes);
        assert_eq!(content_dedup_object_key(&fingerprint), canonical_key);
        let refcount = crate::dedup_refcount::DedupRefCount::read(
            fs.store.pool().raw_primary_store(),
            &fingerprint,
        )
        .expect("read dedup refcount");
        assert!(refcount > 0, "dedup fixture must have a live refcount");
        assert!(fs.reclaim_queue.lock().unwrap().entries().iter().all(|(_, row)| {
            row.family == ReclaimQueueFamily::FilesystemMetadata
        }), "setup must not enqueue unrelated content reclaim");

        (root, fs, redirect_key, canonical_key, fingerprint, refcount)
    }

    fn enqueue_exact_reclaim_entry(fs: &LocalFileSystem, key: ObjectKey) -> ReclaimQueueEntry {
        let entry = ReclaimQueueEntry::new(
            ReclaimObjectKey(*key.as_bytes()),
            -1,
            ReclaimQueueFamily::Extent,
        );
        fs.reclaim_queue.lock().unwrap().insert(entry);
        entry
    }

    fn assert_exact_reclaim_entry_pending(fs: &LocalFileSystem, expected: ReclaimQueueEntry) {
        assert!(fs.reclaim_queue.lock().unwrap().entries().contains(&(expected.object_key, expected)));
    }

    #[test]
    fn reclaim_keeps_entries_pending_when_snapshot_root_authority_is_unprovable() {
        let (root, mut fs) =
            make_test_fs("reclaim_uncertain_snapshot_root").expect("open filesystem");
        fs.stop_background_scheduler();
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.create_file("/snapshot.bin", DEFAULT_FILE_PERMISSIONS)
            .expect("create snapshot file");
        fs.replace_file("/snapshot.bin", b"snapshot-protected payload")
            .expect("write snapshot file");
        fs.sync_all().expect("commit snapshot payload");
        fs.create_snapshot("keep").expect("create snapshot");

        let record = fs.stat("/snapshot.bin").expect("stat snapshot file");
        let content_key = content_object_key_for_version(record.inode_id, record.data_version);
        let queued = enqueue_exact_reclaim_entry(&fs, content_key);
        let snapshot = fs
            .state
            .snapshots
            .get_mut(b"keep".as_slice())
            .expect("snapshot record");
        snapshot.root.transaction_id = snapshot.root.transaction_id.saturating_add(10_000);
        snapshot.root.slot = root_slot_for_transaction(snapshot.root.transaction_id);

        assert!(fs.collect_reclaim_protected_content_keys().is_err());
        let stats = fs
            .drain_local_reclaim_queue_into_store()
            .expect("drain local reclaim queue");
        assert_eq!(stats.entries_drained, 0);
        assert_exact_reclaim_entry_pending(&fs, queued);
        assert!(fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, content_key)
            .expect("strict read after refused reclaim")
            .is_some());

        drop(fs);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(feature = "data-policy")]
    fn make_dedup_redirect_unreachable(fs: &mut LocalFileSystem, redirect_key: ObjectKey) {
        // A selected root initially protects the redirect. Hold out only
        // that queue row while publishing the unlink, then inject failure
        // into the actual handoff after no retained root can name it.
        assert!(fs.collect_reclaim_protected_content_keys()
            .expect("collect selected-root content keys").contains(&redirect_key));
        fs.unlink("/dedup.bin").expect("unlink dedup file");
        let redirect_reclaim_key = ReclaimObjectKey(*redirect_key.as_bytes());
        assert!(fs.reclaim_queue.lock().unwrap().delete(&redirect_reclaim_key),
            "unlink must queue the exact dedup redirect");
        fs.do_commit().expect("commit dedup unlink");
        assert!(
            !fs.collect_reclaim_protected_content_keys()
                .expect("collect retired-root content keys")
                .contains(&redirect_key),
            "the redirect must become reclaimable after its content root retires"
        );
        assert_eq!(
            fs.reclaim_queue.lock().unwrap().entries_by_family(ReclaimQueueFamily::Extent),
            Vec::new(),
            "other content unlink obligations must drain after fallback-root retirement"
        );
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn reclaim_refuses_substituted_redirect_before_refcount_or_delete() {
        let (_root, mut fs, redirect_key, canonical_key, fingerprint, refcount_before) =
            dedup_reclaim_fixture("reclaim_substituted_redirect");
        make_dedup_redirect_unreachable(&mut fs, redirect_key);
        let substituted_redirect =
            encode_dedup_redirect(ObjectKey::from_name(b"substituted-dedup-target"));
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .put(redirect_key, &substituted_redirect)
            .expect("substitute raw redirect without replacing its receipt");
        fs.store
            .pool_mut()
            .sync_all()
            .expect("sync substituted redirect");
        assert!(fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, redirect_key)
            .is_err());

        let queued = enqueue_exact_reclaim_entry(&fs, redirect_key);
        fs.drain_local_reclaim_queue_into_store()
            .expect("drain local reclaim queue");

        assert_exact_reclaim_entry_pending(&fs, queued);
        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(
                fs.store.pool().raw_primary_store(),
                &fingerprint,
            )
            .expect("read retained refcount"),
            refcount_before,
            "a receipt-mismatched redirect must not decrement canonical lifetime"
        );
        assert!(fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, canonical_key)
            .expect("strict canonical read after refusal")
            .is_some());
        assert_eq!(
            fs.store
                .pool()
                .raw_primary_store()
                .get(redirect_key)
                .expect("read retained raw redirect"),
            Some(substituted_redirect),
            "reclaim must not delete a redirect whose current receipt rejects its bytes"
        );
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn reclaim_refuses_receiptless_canonical_before_refcount_or_redirect_delete() {
        let (_root, mut fs, redirect_key, canonical_key, fingerprint, refcount_before) =
            dedup_reclaim_fixture("reclaim_receiptless_canonical");
        make_dedup_redirect_unreachable(&mut fs, redirect_key);
        let canonical_payload = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, canonical_key)
            .expect("strict canonical read")
            .expect("canonical exists")
            .0;
        assert!(fs
            .store
            .pool_mut()
            .delete(DeviceIoClass::Data, canonical_key)
            .expect("remove canonical receipt and payload"));
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .put(canonical_key, &canonical_payload)
            .expect("stage receiptless canonical bytes");
        fs.store
            .pool_mut()
            .sync_all()
            .expect("sync receiptless canonical");
        assert!(fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, canonical_key)
            .is_err());

        let queued = enqueue_exact_reclaim_entry(&fs, redirect_key);
        fs.drain_local_reclaim_queue_into_store()
            .expect("drain local reclaim queue");

        assert_exact_reclaim_entry_pending(&fs, queued);
        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(
                fs.store.pool().raw_primary_store(),
                &fingerprint,
            )
            .expect("read retained refcount"),
            refcount_before,
            "a receiptless canonical must not decrement canonical lifetime"
        );
        assert!(fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, redirect_key)
            .expect("strict redirect read after refusal")
            .is_some());
        assert_eq!(
            fs.store
                .pool()
                .raw_primary_store()
                .get(canonical_key)
                .expect("read retained canonical bytes"),
            Some(canonical_payload),
            "receiptless canonical bytes must remain untouched for diagnosis"
        );
    }

    #[test]
    #[cfg(feature = "data-policy")]
    fn reclaim_preflight_delete_failure_retries_dedup_refcount_once() {
        let (_root, mut fs, redirect_key, canonical_key, fingerprint, refcount_before) =
            dedup_reclaim_fixture("reclaim_delete_failure_refcount");

        make_dedup_redirect_unreachable(&mut fs, redirect_key);
        assert!(
            fs.store
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, redirect_key)
                .expect("strict retained redirect read")
                .is_some(),
            "withholding the exact queue entry must retain the redirect for fault injection"
        );
        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(
                fs.store.pool().raw_primary_store(),
                &fingerprint,
            )
            .expect("read refcount before injected delete"),
            refcount_before,
            "fixture setup must preserve canonical lifetime"
        );

        let queued = enqueue_exact_reclaim_entry(&fs, redirect_key);
        fs.persist_local_reclaim_queue(true)
            .expect("persist exact queue before injecting handoff failure");

        let mut failure = tidefs_local_object_store::FaultInjectionConfig::off();
        failure.write_failure_probability = 1.0;
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .enable_fault_injection(failure);
        fs.drain_local_reclaim_queue_into_store()
            .expect("drain local reclaim queue");
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .disable_fault_injection();

        assert_exact_reclaim_entry_pending(&fs, queued);
        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(
                fs.store.pool().raw_primary_store(),
                &fingerprint,
            )
            .expect("read retained refcount after failed delete"),
            refcount_before,
            "a failed redirect delete must not consume canonical lifetime"
        );
        let redirect_was_absent_after_failure = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, redirect_key)
            .expect("strict redirect read after failed delete preflight")
            .is_none();
        assert!(
            !redirect_was_absent_after_failure,
            "a refused deletion handoff must preserve the exact redirect authority"
        );

        fs.drain_local_reclaim_queue_into_store()
            .expect("drain local reclaim queue");

        assert_eq!(
            crate::dedup_refcount::DedupRefCount::read(
                fs.store.pool().raw_primary_store(),
                &fingerprint,
            )
            .expect("read refcount after successful retry"),
            refcount_before.saturating_sub(1),
            "the successful retry must consume the preserved redirect lifetime exactly once"
        );
        assert!(
            fs.store
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, redirect_key)
                .expect("strict redirect read after successful retry")
                .is_none(),
            "retry must commit the deletion after the refused preflight preserved authority"
        );
        assert!(fs
            .reclaim_queue
            .lock()
            .unwrap()
            .entries()
            .iter()
            .all(|(key, _entry)| key.0 != *redirect_key.as_bytes()));
        assert!(fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, canonical_key)
            .expect("strict canonical read after successful retry")
            .is_some());
    }

    #[test]
    fn reclaim_delta_recorded_on_unlink() {
        let root = std::env::temp_dir().join("rd_test_unlink");
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        let mut fs = LocalFileSystem::open(&root).expect("open");
        fs.create_file("/file", 0o644).expect("create_file");
        fs.write_file("/file", 0, &[0u8; 4096]).expect("write");
        fs.do_commit().expect("commit");

        // Before unlink, reclaim queue should be empty.
        assert!(fs.reclaim_queue_depth() == 0);

        // Disable auto-commit so reclaim deltas stay in the queue for inspection.
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.unlink("/file").expect("unlink");

        // After unlink (nlink 0), reclaim queue should have at least two entries
        // (Extent delta + InodeTombstone).  The exact count varies with the number
        // of object-key variants produced by record_reclaim_delta.
        let q = fs.reclaim_queue.lock().unwrap();
        let count = q.len();
        assert!(
            count >= 2,
            "reclaim queue should have at least 2 entries after unlink, got {count}"
        );
        let entries = q.entries();
        // First entry should be an Extent delta (per-object count, not byte count).
        let extent_entry = entries
            .iter()
            .find(|(_, e)| e.family == ReclaimQueueFamily::Extent);
        assert!(
            extent_entry.is_some(),
            "must have an Extent reclaim entry after unlink"
        );
        assert_eq!(
            extent_entry.unwrap().1.delta,
            -1,
            "extent delta should be -1 (per-object)"
        );
        // Must have an InodeTombstone entry.
        let tombstone = entries
            .iter()
            .find(|(_, e)| e.family == ReclaimQueueFamily::InodeTombstone);
        assert!(
            tombstone.is_some(),
            "must have an InodeTombstone entry after unlink"
        );
        assert_eq!(
            tombstone.unwrap().1.delta,
            -1,
            "inode tombstone delta should be -1"
        );
    }

    #[test]
    fn empty_file_unlink_records_only_inode_tombstone_reclaim() {
        let root = tempfile::tempdir().expect("tempdir");
        let mut fs = LocalFileSystem::open(root.path()).expect("open");
        fs.create_file("/empty", 0o644).expect("create_file");
        fs.do_commit().expect("commit");

        assert_eq!(fs.reclaim_queue_depth(), 0);

        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.unlink("/empty").expect("unlink");

        let q = fs.reclaim_queue.lock().unwrap();
        assert_eq!(q.len(), 1);
        let entries = q.entries();
        assert!(
            entries
                .iter()
                .all(|(_, entry)| entry.family != ReclaimQueueFamily::Extent),
            "zero-length unlink should not enqueue content extent reclaim entries"
        );
        let tombstone_count = entries
            .iter()
            .filter(|(_, entry)| entry.family == ReclaimQueueFamily::InodeTombstone)
            .count();
        assert_eq!(tombstone_count, 1);
    }

    #[test]
    fn reclaim_delta_recorded_on_truncate_shrink() {
        let (_root, mut fs) = make_test_fs("rd_test_trunc").expect("open");
        fs.stop_background_scheduler();
        let file = fs.create_file("/file", 0o644).expect("create file");
        fs.write_file("/file", 0, &[0x5a; 8192]).expect("write");
        fs.sync_all().expect("commit original content");
        fs.set_auto_commit(false).expect("hold shrink for inspection");

        // The Pool may already owe retirement for unrelated objects. Inspect
        // the predecessor manifest, not the total number of queued entries.
        let old = fs.committed_inode_record(file.inode_id).expect("committed inode");
        let key = fs.object_keyspace().content(file.inode_id, old.data_version);
        let key = ReclaimObjectKey(*key.as_bytes());
        assert_eq!(fs.reclaim_queue.lock().unwrap().get(&key), None);
        fs.truncate_file("/file", 4096).expect("shrink");
        assert_eq!(
            fs.reclaim_queue.lock().unwrap().get(&key),
            Some(ReclaimQueueEntry::new(key, -1, ReclaimQueueFamily::Extent))
        );
    }

    #[test]
    fn reclaim_delta_recorded_on_rename_overwrite() {
        let root = std::env::temp_dir().join("rd_test_rename");
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        let mut fs = LocalFileSystem::open(&root).expect("open");
        fs.create_file("/old", 0o644).expect("create old");
        fs.write_file("/old", 0, &[0u8; 2048]).expect("write old");
        fs.create_file("/new", 0o644).expect("create new");
        fs.write_file("/new", 0, &[0u8; 1024]).expect("write new");
        fs.do_commit().expect("commit");

        fs.rename("/old", "/new", false).expect("rename");

        // rename must atomically replace /new with /old: old name gone,
        // new name holds old content.
        assert!(
            fs.stat("/old").is_err(),
            "/old must be gone after rename-overwrite"
        );
        let dest_attr = fs.stat("/new").expect("/new must exist after rename");
        assert_eq!(dest_attr.size, 2048, "/new size must match old content");
    }

    fn prepared_idle_reclaim_keys(fs: &mut LocalFileSystem) -> Arc<HashSet<ObjectKey>> {
        let generation = fs.store.generation();
        for _ in 0..1024 {
            if let Some(protection) = &fs.filesystem.idle_reclaim_protection {
                if protection.pool_generation == generation {
                    return Arc::clone(&protection.keys);
                }
            }
            assert!(
                fs.advance_idle_reclaim_protection(generation, 1, 1, Duration::MAX)
                    .unwrap()
                    <= 1
            );
        }
        panic!("idle reclaim did not complete the exact root walk");
    }

    #[test]
    fn mounted_idle_reclaim_keeps_pending_obligations_durable() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = LocalFileSystem::open(root.path()).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_file("/keep", 0o644).unwrap();
        fs.write_file("/keep", 0, &[0x33; 4096]).unwrap();
        fs.create_file("/drop", 0o644).unwrap();
        fs.write_file("/drop", 0, &[0x44; 4096]).unwrap();
        fs.sync_all().unwrap();
        fs.set_auto_commit(false).unwrap();
        fs.unlink("/drop").unwrap();
        assert_eq!(
            fs.drain_idle_reclaim(16).unwrap(),
            0,
            "private changes must not be handed off"
        );
        fs.sync_all().unwrap();
        let persisted =
            reclaim_persistence::load(&fs.store, fs.object_keyspace()).unwrap();
        assert!(
            !persisted.is_empty(),
            "the acknowledged unlink must retain its reclaim obligations"
        );
        assert_eq!(
            persisted.entries(),
            fs.reclaim_queue.lock().unwrap().entries()
        );
        assert!(fs.has_idle_reclaim_work());
        assert!(
            fs.idle_reclaim_slice(1, 1, Duration::MAX)
                .unwrap()
                .preparing
        );
        assert_eq!(fs.reclaim_queue_depth(), persisted.len());
        prepared_idle_reclaim_keys(&mut fs);
        assert_eq!(fs.drain_idle_reclaim(1).unwrap(), 1);
        assert_eq!(fs.reclaim_queue_depth(), persisted.len() - 1);
        fs.close_mounted().unwrap();
        drop(fs);
        let fs = LocalFileSystem::open(root.path()).unwrap();
        assert!(fs.stat("/drop").is_err());
        assert_eq!(fs.read_file("/keep").unwrap(), vec![0x33; 4096]);
    }

    #[test]
    fn mounted_queue_persists_exact_debt_beyond_one_pool_object() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member)
            .unwrap()
            .set_len(256 << 20)
            .unwrap();
        let open = || {
            LocalFileSystem::open_with_block_devices(
                root.path(),
                std::slice::from_ref(&member),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
            )
        };
        let mut fs = open().unwrap();
        fs.stop_background_scheduler();
        let keyspace = fs.object_keyspace();
        {
            let mut queue = fs.reclaim_queue.lock().unwrap();
            for i in 0..110_400_u32 {
                let mut key = [0; 32];
                key[..4].copy_from_slice(&i.to_be_bytes());
                let family = if i % 2 == 0 {
                    ReclaimQueueFamily::FilesystemMetadata
                } else {
                    ReclaimQueueFamily::Extent
                };
                queue.insert(ReclaimQueueEntry::new(ReclaimObjectKey(key), -1, family));
            }
            assert_eq!(queue.encoded_len(), 4_636_844);
        }
        fs.persist_local_reclaim_queue(true)
            .expect("durably persist every obligation without widening the object limit");
        let expected = fs.reclaim_queue.lock().unwrap().entries();
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let reopened = open().unwrap();
        let actual = reclaim_persistence::load(&reopened.store, keyspace).unwrap();
        assert_eq!(actual.entries(), expected);
    }

    #[test]
    fn mounted_checkpoint_retires_unreachable_metadata_but_keeps_snapshot_manifest() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let open = || {
            LocalFileSystem::open_with_block_devices(
                root.path(),
                std::slice::from_ref(&member),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
            )
        };
        let mut fs = open().unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_file("/keep", 0o644).unwrap();
        fs.write_file("/keep", 0, &[0x51; 4096]).unwrap();
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        let retained = keyspace
            .transaction_manifest(fs.selected_current_root_summary().unwrap().transaction_id);
        let id = keyspace.dataset_id();
        let retained_typed = fs.store.dataset_root(id).unwrap().object_key;
        fs.create_snapshot("hold").unwrap();
        let obsolete_typed = fs.store.dataset_root(id).unwrap().object_key;
        let obsolete = keyspace
            .transaction_manifest(fs.selected_current_root_summary().unwrap().transaction_id);
        assert_ne!(retained, obsolete);
        fs.create_file("/next", 0o644).unwrap();
        fs.sync_all().unwrap();
        let current = keyspace
            .transaction_manifest(fs.selected_current_root_summary().unwrap().transaction_id);
        let current_typed = fs.store.dataset_root(id).unwrap().object_key;
        let queued = reclaim_persistence::load(&fs.store, keyspace).unwrap();
        assert!(queued
            .entries_by_family(ReclaimQueueFamily::FilesystemMetadata)
            .iter()
            .any(|(key, _)| key.0 == *obsolete.as_bytes()));
        assert!(queued.entries_by_family(ReclaimQueueFamily::FilesystemMetadata).iter()
            .any(|(key, _)| key.0 == *obsolete_typed.as_bytes()));
        for i in 0..31_u8 {
            let pool = fs.store.pool_mut();
            if pool.has_raw_online_checkpoint_work() {
                break;
            }
            let key = ObjectKey::from_name([b'm', i]);
            pool.put(DeviceIoClass::Data, key, &vec![0x39; 2 << 20])
                .unwrap();
            assert!(pool.delete_unreachable_data(key).unwrap());
        }
        assert!(fs.store.pool().has_raw_online_checkpoint_work());
        prepared_idle_reclaim_keys(&mut fs);
        assert!(
            fs.idle_reclaim_slice(16, 256, Duration::MAX)
                .unwrap()
                .checkpoint_bytes
                > 0
        );
        let pool = fs.store.pool();
        assert!(pool
            .get_with_current_receipt(DeviceIoClass::Metadata, obsolete)
            .unwrap()
            .is_none());
        assert!(pool.get_with_current_receipt(DeviceIoClass::Data, obsolete_typed).unwrap().is_none());
        for keep in [retained_typed, current_typed] {
            assert!(pool.get_with_current_receipt(DeviceIoClass::Data, keep).unwrap().is_some());
        }
        for keep in [retained, current] {
            assert!(pool
                .get_with_current_receipt(DeviceIoClass::Metadata, keep)
                .unwrap()
                .is_some());
        }
        // Do not export/flush the in-memory acknowledgements. On reopen the
        // old durable queue may still request the already absent pair.
        let durable = reclaim_persistence::load(&fs.store, keyspace).unwrap();
        assert!(durable.entries_by_family(ReclaimQueueFamily::FilesystemMetadata).iter()
            .any(|(key, _)| key.0 == *obsolete.as_bytes()));
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let cold = open().unwrap();
        assert_eq!(cold.read_file("/keep").unwrap(), vec![0x51; 4096]);
        let pool = cold.store.pool();
        assert!(pool
            .get_with_current_receipt(DeviceIoClass::Metadata, obsolete)
            .unwrap()
            .is_none());
        assert!(pool.get_with_current_receipt(DeviceIoClass::Data, obsolete_typed).unwrap().is_none());
        for keep in [retained_typed, current_typed] {
            assert!(pool.get_with_current_receipt(DeviceIoClass::Data, keep).unwrap().is_some());
        }
        for keep in [retained, current] {
            assert!(pool
                .get_with_current_receipt(DeviceIoClass::Metadata, keep)
                .unwrap()
                .is_some());
        }
    }

    #[test]
    fn mounted_idle_reclaim_gets_a_turn_after_a_raw_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let metadata = root.path().join("metadata");
        std::fs::create_dir(&metadata).unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices(
            &metadata,
            &[member],
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_file("/guard", 0o644).unwrap();
        fs.write_file("/guard", 0, &[0x51; 4096]).unwrap();
        fs.sync_all().unwrap();
        fs.create_file("/drop", 0o644).unwrap();
        fs.write_file("/drop", 0, &[0x73; 4096]).unwrap();
        fs.sync_all().unwrap();
        fs.unlink("/drop").unwrap();
        fs.sync_all().unwrap();

        // Fill append space with retired scratch records without creating new
        // filesystem roots or involving the carrier's idle timer.
        let scratch = vec![0x39; 2 << 20];
        let press = |fs: &mut LocalFileSystem, round: u8| {
            for i in 0..31_u8 {
                let pool = fs.store.pool_mut();
                if pool.has_raw_online_checkpoint_work() {
                    return;
                }
                let key = ObjectKey::from_name([round, i]);
                pool.put(DeviceIoClass::Data, key, &scratch).unwrap();
                assert!(pool.delete_unreachable_data(key).unwrap());
            }
            panic!("member did not reach raw checkpoint pressure");
        };
        // A tombstone is not included in the immutable pair batch. The
        // previous guarantee still applies to obligations left by the batch.
        let tombstone = ReclaimObjectKey(*ObjectKey::from_name(b"ordinary-tombstone").as_bytes());
        fs.reclaim_queue.lock().unwrap().insert(ReclaimQueueEntry::new(
            tombstone, -1, ReclaimQueueFamily::InodeTombstone,
        ));
        press(&mut fs, 0);
        prepared_idle_reclaim_keys(&mut fs);
        assert!(fs.idle_reclaim_slice(16, 1, Duration::MAX).unwrap().checkpoint_bytes > 0);
        assert!(fs.reclaim_queue.lock().unwrap().entries().iter().any(|(key, _)| *key == tombstone));

        press(&mut fs, 1);
        let pending = fs.reclaim_queue_depth();
        assert!(pending > 0);
        assert_eq!(fs.mounted_mutation_quiescence_failure(), None);
        assert!(fs.store.pool().has_raw_online_checkpoint_work());
        for _ in 0..64 {
            let slice = fs.idle_reclaim_slice(16, 1, Duration::MAX).unwrap();
            assert_eq!(slice.checkpoint_bytes, 0, "checkpoint preempted the handoff");
            if slice.entries_drained > 0 {
                break;
            }
            assert!(slice.preparing, "reclaim made no progress: {slice:?}");
        }
        assert!(fs.reclaim_queue_depth() < pending);
        assert_eq!(fs.read_file("/guard").unwrap(), vec![0x51; 4096]);
        assert!(fs.stat("/drop").is_err());
    }

    #[test]
    fn mounted_idle_reclaim_reuses_protection_only_until_root_changes() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = LocalFileSystem::open(root.path()).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_file("/first", 0o644).unwrap();
        fs.write_file("/first", 0, &[0x33; 4096]).unwrap();
        fs.sync_all().unwrap();
        let first = prepared_idle_reclaim_keys(&mut fs);
        assert!(Arc::ptr_eq(&first, &prepared_idle_reclaim_keys(&mut fs)));

        // Leave an earlier-generation walk unfinished, then publish another
        // root. It must not be completed or consumed under the new epoch.
        fs.filesystem.idle_reclaim_protection = None;
        let prior_generation = fs.store.generation();
        fs.advance_idle_reclaim_protection(prior_generation, 1, 1, Duration::MAX)
            .unwrap();
        assert!(fs.filesystem.idle_reclaim_preparation.is_some());
        fs.create_file("/second", 0o644).unwrap();
        fs.write_file("/second", 0, &[0x44; 4096]).unwrap();
        fs.sync_all().unwrap();
        let second = prepared_idle_reclaim_keys(&mut fs);
        assert_eq!(
            *second,
            fs.collect_reclaim_protected_content_keys().unwrap()
        );
        assert!(!Arc::ptr_eq(&first, &second));
        let record = fs
            .filesystem
            .state
            .inodes
            .values()
            .find(|record| {
                record.size == 4096
                    && second.contains(
                        &fs.object_keyspace()
                            .content(record.inode_id, record.data_version),
                    )
                    && !first.contains(
                        &fs.object_keyspace()
                            .content(record.inode_id, record.data_version),
                    )
            })
            .unwrap();
        let new_key = fs
            .object_keyspace()
            .content(record.inode_id, record.data_version);
        fs.reclaim_queue
            .lock()
            .unwrap()
            .insert(ReclaimQueueEntry::new(
                ReclaimObjectKey(*new_key.as_bytes()),
                -1,
                QueueFamily::Extent,
            ));
        assert_eq!(fs.drain_idle_reclaim(1).unwrap(), 0);
        assert!(Arc::ptr_eq(&second, &prepared_idle_reclaim_keys(&mut fs)));
        assert_eq!(fs.read_file("/second").unwrap(), vec![0x44; 4096]);
        fs.close_mounted().unwrap();
        drop(fs);
        let fs = LocalFileSystem::open(root.path()).unwrap();
        assert_eq!(fs.read_file("/first").unwrap(), vec![0x33; 4096]);
        assert_eq!(fs.read_file("/second").unwrap(), vec![0x44; 4096]);
    }

    #[test]
    fn mounted_idle_reclaim_keeps_protection_with_its_dataset_engine() {
        let root = tempfile::tempdir().unwrap();
        let device = root.path().join("member.img");
        std::fs::File::create(&device)
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices(
            root.path(),
            &[device],
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs.create_filesystem_dataset(
            "child",
            DatasetId::from_bytes([0x42; 16]),
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .unwrap();
        fs.create_file("/keep", 0o644).unwrap();
        fs.write_file("/keep", 0, &[0x33; 4096]).unwrap();
        fs.sync_all().unwrap();
        let primary = SharedPoolDatasetOwner::new(fs);
        let child = primary.attach_filesystem("child", false).unwrap();
        {
            let mut attached = child.borrow_mut();
            attached.stop_background_scheduler();
            attached.create_file("/keep", 0o644).unwrap();
            attached.write_file("/keep", 0, &[0x44; 4096]).unwrap();
            attached.sync_all().unwrap();
        }
        let (generation, primary_keys) = {
            let mut owner = primary.borrow_mut();
            let generation = owner.store.generation();
            (generation, prepared_idle_reclaim_keys(&mut owner))
        };
        let child_keys = {
            let mut owner = child.borrow_mut();
            assert_eq!(owner.store.generation(), generation);
            let actual = prepared_idle_reclaim_keys(&mut owner);
            assert_eq!(
                *actual,
                owner.collect_reclaim_protected_content_keys().unwrap()
            );
            actual
        };
        assert_ne!(*primary_keys, *child_keys);
        let mut owner = primary.borrow_mut();
        assert_eq!(owner.store.generation(), generation);
        assert!(Arc::ptr_eq(
            &primary_keys,
            &prepared_idle_reclaim_keys(&mut owner)
        ));
        assert_eq!(owner.read_file("/keep").unwrap(), vec![0x33; 4096]);
    }

    #[test]
    fn mounted_idle_reclaim_preserves_open_read_until_mutating_handoff() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
        let mut fs = LocalFileSystem::open_with_block_devices(
            root.path(),
            &[member],
            StoreOptions::default(),
            RootAuthenticationKey::demo_key(),
        )
        .unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_filesystem_dataset(
            "child",
            DatasetId::from_bytes([0x42; 16]),
            Vec::new(),
            DatasetFlags::default_create(),
            SyncGuarantee::Local,
        )
        .unwrap();
        fs.create_file("/obsolete", 0o644).unwrap();
        fs.write_file("/obsolete", 0, &[0x33; 4096]).unwrap();
        fs.sync_all().unwrap();
        let primary = SharedPoolDatasetOwner::new(fs);
        let child = primary.attach_filesystem("child", false).unwrap();
        let mut bytes = vec![0x33; 2 * 1024 * 1024];
        let len = bytes.len() / 2;
        bytes[len..].fill(0x44);
        let inode = {
            let mut attached = child.borrow_mut();
            attached.create_file("/keep", 0o644).unwrap();
            attached.write_file("/keep", 0, &bytes).unwrap();
            attached.sync_all().unwrap();
            attached.stat("/keep").unwrap().inode_id
        };
        {
            let mut owner = primary.borrow_mut();
            owner.unlink("/obsolete").unwrap();
            owner.sync_all().unwrap();
            assert!(owner.has_idle_reclaim_work());
            assert!(!owner.store.pool().has_raw_online_checkpoint_work());
        }

        child.publish_open_read(inode, 9, 1);
        assert!(child.open_file_reads.lock().unwrap().iter().any(Option::is_some));
        child.publish_open_read(inode, 10, 1);
        assert_eq!(child.open_file_reads.lock().unwrap().iter().flatten().count(), 1);
        let planning = primary
            .try_borrow_mut().unwrap()
            .idle_reclaim_slice(16, 1, Duration::MAX)
            .unwrap();
        assert!(planning.preparing);
        for offset in [0, len] {
            assert_eq!(
                child.read_open_range(inode, 9, 1, offset as u64, len).unwrap().unwrap(),
                &bytes[offset..offset + len],
            );
        }
        assert!(child.open_file_reads.lock().unwrap().iter().any(Option::is_some));
        for _ in 0..1024 {
            let slice = primary.try_borrow_mut().unwrap()
                .idle_reclaim_slice(16, 1, Duration::MAX).unwrap();
            if !slice.preparing {
                assert!(child.open_file_reads.lock().unwrap().iter().all(Option::is_none));
                assert_eq!(child.borrow().read_file("/keep").unwrap(), bytes);
                return;
            }
            assert!(child.open_file_reads.lock().unwrap().iter().any(Option::is_some));
        }
        panic!("idle reclaim did not reach its handoff");
    }

    #[test]
    fn rotating_raw_handoff_checks_held_roots_after_a_receipt_changes() {
        rotating_raw_handoff_checks_held_roots(1);
    }

    #[test]
    fn rotating_mirror_handoff_checks_held_roots_after_a_receipt_changes() {
        rotating_raw_handoff_checks_held_roots(2);
    }

    fn rotating_raw_handoff_checks_held_roots(copies: u8) {
        let root = tempfile::tempdir().unwrap();
        let members = (0..copies).map(|index| {
            let member = root.path().join(format!("member-{index}.img"));
            std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
            member
        }).collect::<Vec<_>>();
        let mut fs = LocalFileSystem::open_with_block_devices_and_recovery_policy(
            root.path(), &members, "tidefs", PoolRedundancyPolicy::replicated(copies),
            StoreOptions::default(), RootAuthenticationKey::demo_key(), RecoveryPolicy::default(),
        ).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_file("/keep", 0o644).unwrap();
        let size = usize::try_from(content_chunk_size()).unwrap();
        let original = vec![0x51; size * 2];
        fs.replace_file("/keep", &original).unwrap();
        fs.sync_all().unwrap();
        let old = fs.stat("/keep").unwrap().inode_id;
        let old_version = fs.filesystem.state.inodes[&old].data_version;
        fs.create_snapshot("hold").unwrap();
        fs.replace_file("/keep", &vec![0x44; size * 2]).unwrap();
        fs.sync_all().unwrap();
        assert!(canonical_reclaim_evidence_enabled(fs.store.pool()));

        let key = fs.object_keyspace().content_chunk(old, old_version, 0);
        assert!(fs
            .collect_canonical_reclaim_protected_keys()
            .unwrap()
            .contains(&key));
        let witness = fs
            .store
            .pool()
            .raw_protection_identity(DeviceIoClass::Data, key)
            .unwrap();
        let candidate = ObjectKey::from_name(b"independent-unreachable-reclaim-candidate");
        let queued = ReclaimObjectKey(*candidate.as_bytes());
        fs.store
            .pool_mut()
            .put(DeviceIoClass::Data, candidate, b"retire")
            .unwrap();
        fs.filesystem.reclaim_queue.lock().unwrap().insert(ReclaimQueueEntry::new(
            queued,
            -1,
            ReclaimQueueFamily::Extent,
        ));
        let current = fs
            .store
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, key)
            .unwrap()
            .unwrap()
            .0;
        fs.store
            .pool_mut()
            .put(DeviceIoClass::Data, key, b"wrong receipted payload")
            .unwrap();
        assert_ne!(
            fs.store.pool().raw_protection_identity(DeviceIoClass::Data, key),
            Some(witness),
        );
        let drain = |fs: &mut LocalFileSystem| {
            fs.drain_local_reclaim_queue_with_limit(LOCAL_RECLAIM_BATCH, true, None)
                .unwrap()
                .entries_drained
        };
        let candidate_exists = |fs: &LocalFileSystem| {
            fs.store
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, candidate)
                .unwrap()
                .is_some()
        };
        assert_eq!(drain(&mut fs), 0);
        assert!(fs
            .filesystem
            .reclaim_queue
            .lock()
            .unwrap()
            .entries()
            .iter()
            .any(|(key, _)| *key == queued));
        assert!(candidate_exists(&fs));

        fs.store
            .pool_mut()
            .put(DeviceIoClass::Data, key, &current)
            .unwrap();
        assert!(drain(&mut fs) > 0);
        assert!(!candidate_exists(&fs));
        assert!(fs
            .collect_canonical_reclaim_protected_keys()
            .unwrap()
            .contains(&key));
    }

    #[test]
    fn mounted_mirror_retains_exact_tables_but_publishes_changes() {
        let root = tempfile::tempdir().unwrap();
        let members = ["member-a.img", "member-b.img"].map(|name| {
            let path = root.path().join(name);
            std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
            path
        });
        let open = |policy| {
            LocalFileSystem::open_with_block_devices_and_recovery_policy(
                root.path(),
                &members,
                "tidefs",
                PoolRedundancyPolicy::replicated(2),
                StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
                policy,
            ).unwrap()
        };
        let mut fs = open(RecoveryPolicy::default());
        fs.stop_background_scheduler();
        let keyspace = fs.object_keyspace();
        let quota = keyspace.scope(quota_table_object_key());
        let features = keyspace.feature_flags_roots();
        let read = |fs: &LocalFileSystem, key| {
            fs.store.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap()
        };
        fs.create_file("/before", 0o644).unwrap();
        fs.sync_all().unwrap();
        let first = read(&fs, quota);
        let flags = read(&fs, features);
        fs.rename("/before", "/after", false).unwrap();
        fs.sync_all().unwrap();
        assert_eq!(read(&fs, quota), first);
        assert_eq!(read(&fs, features), flags);

        let limit = quota::QuotaConfig { hard_limit_bytes: 4096, ..Default::default() };
        fs.filesystem.state.quota_table.set_quota(ROOT_INODE_ID, limit);
        fs.create_dir("/guard", 0o755).unwrap();
        fs.sync_all().unwrap();
        let updated = read(&fs, quota);
        assert!(updated.1.generation > first.1.generation);
        assert_ne!(updated.0, first.0);
        fs.close_mounted().unwrap();
        drop(fs);

        let fs = open(RecoveryPolicy::ReadOnly);
        assert_eq!(read(&fs, quota), updated);
        assert_eq!(read(&fs, features), flags);
        assert_eq!(fs.filesystem.state.quota_table.get(ROOT_INODE_ID).unwrap().config, limit);
        assert!(fs.stat("/before").is_err());
        assert!(fs.stat("/after").is_ok());
        assert!(fs.stat("/guard").is_ok());
    }

    #[test]
    fn healthy_mounted_commit_leaves_unprocessed_reclaim_durable() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = LocalFileSystem::open(root.path()).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.set_auto_commit(false).unwrap();
        fs.create_file("/keep", 0o644).unwrap();
        fs.write_file("/keep", 0, &[0x33; 4096]).unwrap();
        fs.sync_all().unwrap();
        {
            let mut queue = fs.reclaim_queue.lock().unwrap();
            for i in 0..MOUNTED_RECLAIM_DEBT_THRESHOLD {
                let key = ObjectKey::from_name(format!("bounded-absent-{i}").as_bytes());
                queue.insert(ReclaimQueueEntry::new(
                    ReclaimObjectKey(*key.as_bytes()),
                    -1,
                    QueueFamily::Extent,
                ));
            }
        }
        fs.write_file("/keep", 0, &[0x44; 4096]).unwrap();
        let before = fs.reclaim_stats();
        fs.sync_all().unwrap();
        let after = fs.reclaim_stats();
        assert_eq!(
            after.total_reclaim_entries_drained - before.total_reclaim_entries_drained,
            MOUNTED_RECLAIM_COMMIT_SLICE as u64,
        );
        let persisted =
            reclaim_persistence::load(&fs.store, fs.object_keyspace()).unwrap();
        assert_eq!(
            persisted.entries(),
            fs.reclaim_queue.lock().unwrap().entries()
        );
        assert!(persisted.len() >= MOUNTED_RECLAIM_DEBT_THRESHOLD - MOUNTED_RECLAIM_COMMIT_SLICE);
        assert_eq!(fs.read_file("/keep").unwrap(), vec![0x44; 4096]);
    }

    #[test]
    fn mounted_idle_inline_cleanup_refusal_retains_the_exact_replay_queue() {
        let root = tempfile::tempdir().unwrap();
        let member = root.path().join("member.img");
        std::fs::File::create(&member).unwrap().set_len(16 << 20).unwrap();
        let open = || {
            let mut fs = LocalFileSystem::open_with_block_devices(
                root.path(), std::slice::from_ref(&member), StoreOptions::default(),
                RootAuthenticationKey::demo_key(),
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open();
        fs.create_file("/keep", 0o640).unwrap();
        fs.write_file("/keep", 0, &[0x35; 4096]).unwrap();
        fs.sync_all().unwrap();
        let keyspace = fs.object_keyspace();
        assert!(fs.store.pool().has_single_raw_checkpoint_inventory());
        assert!(fs.store.filesystem_reclaim_index(keyspace.dataset_id()).unwrap().is_none());
        let already_absent = ReclaimObjectKey([0xc3; 32]);
        {
            let mut queue = fs.filesystem.reclaim_queue.lock().unwrap();
            // All keys are exact, absent objects. Keep other obligations
            // pending to give the smaller queue a nontrivial wire size.
            for i in 0..1536_u32 {
                let mut key = [0x73; 32];
                key[..4].copy_from_slice(&i.to_le_bytes());
                queue.insert(ReclaimQueueEntry::new(ReclaimObjectKey(key), -1, QueueFamily::Extent));
            }
            queue.insert(ReclaimQueueEntry::new(already_absent, -1, QueueFamily::Extent));
        }
        fs.persist_local_reclaim_queue(true).unwrap();
        let done = BTreeSet::from([already_absent]);
        let exact = reclaim_persistence::load(&fs.store, keyspace).unwrap().entries();
        assert!(exact.iter().any(|(key, _)| *key == already_absent));
        let mut i = 0_u32;
        for size in [1 << 20, 128 << 10, 4 << 10, 256] {
            let bytes = vec![0x51; size];
            loop {
                let mut refused = false;
                match fs.store.pool_mut().put_metadata_with_preflight(
                    ObjectKey::from_name(i.to_le_bytes()), &bytes, &mut refused,
                ) {
                    Ok(()) => i += 1,
                    Err(tidefs_local_object_store::StoreError::NoSpace) if refused => break,
                    result => panic!("cannot set up exact physical append refusal: {result:?}"),
                }
                assert!(i < 1024, "append pressure should be bounded by member size");
            }
        }
        let birth = fs.store.pool().raw_member_next_records();
        let selector = fs.store.generation();
        assert!(!fs.forget_completed_reclaim_entries(&done, true).unwrap());
        assert_eq!(fs.store.pool().raw_member_next_records(), birth);
        assert_eq!(fs.store.generation(), selector);
        assert_eq!(fs.filesystem.reclaim_queue.lock().unwrap().entries(), exact);
        assert_eq!(reclaim_persistence::load(&fs.store, keyspace).unwrap().entries(), exact);
        fs.ensure_mutation_allowed("another mounted mutation").unwrap();
        assert_eq!(fs.read_file("/keep").unwrap(), &[0x35; 4096]);
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
        drop(fs);
        let mut fs = open();
        assert_eq!(reclaim_persistence::load(&fs.store, keyspace).unwrap().entries(), exact);
        assert_eq!(fs.read_file("/keep").unwrap(), &[0x35; 4096]);
        fs.recovery_policy = RecoveryPolicy::ReadOnly;
    }

    #[test]
    fn mounted_idle_reclaim_reports_fault_and_requires_reopen() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = LocalFileSystem::open(root.path()).unwrap();
        fs.stop_background_scheduler();
        fs.enable_idle_reclaim();
        fs.create_file("/keep", 0o644).unwrap();
        fs.write_file("/keep", 0, &[0x33; 4096]).unwrap();
        fs.sync_all().unwrap();
        // Force a new queue record in the idle consumer, and fail that write.
        let key = ObjectKey::from_name(b"idle-reclaim-fault-fixture");
        fs.reclaim_queue
            .lock()
            .unwrap()
            .insert(ReclaimQueueEntry::new(
                ReclaimObjectKey(*key.as_bytes()),
                -1,
                QueueFamily::Extent,
            ));
        prepared_idle_reclaim_keys(&mut fs);
        let mut failure = tidefs_local_object_store::FaultInjectionConfig::off();
        failure.write_failure_probability = 1.0;
        fs.store
            .pool_mut()
            .raw_primary_store_mut()
            .enable_fault_injection(failure);
        assert!(matches!(
            fs.drain_idle_reclaim(1),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(matches!(
            fs.fsync_all(),
            Err(FileSystemError::MutationRequiresReopen { .. })
        ));
        assert!(fs.close_mounted().is_err());
        drop(fs);
        let fs = LocalFileSystem::open(root.path()).unwrap();
        assert_eq!(fs.read_file("/keep").unwrap(), vec![0x33; 4096]);
    }

    #[test]
    fn unlink_reclaim_preserves_retained_data_after_reopen() {
        let keep = [0xbb; 4096];
        let removed = [0xaa; 4096];
        for snapshot in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let open = || LocalFileSystem::open(root.path()).unwrap();
            let mut fs = open();
            fs.create_file("/keep", 0o644).unwrap();
            fs.write_file("/keep", 0, &keep).unwrap();
            fs.create_file("/drop", 0o644).unwrap();
            fs.write_file("/drop", 0, &removed).unwrap();
            fs.sync_all().unwrap();
            if snapshot {
                fs.create_snapshot("hold").unwrap();
            }
            let committed = fs.selected_current_root_summary().unwrap();
            let record = fs.stat("/drop").unwrap();
            assert_eq!(fs.reclaim_queue_depth(), 0);
            fs.set_auto_commit(false).unwrap();
            fs.unlink("/drop").unwrap();
            assert!(fs.reclaim_queue_depth() >= 2);
            let content = fs
                .object_keyspace()
                .content(record.inode_id, record.data_version);
            let retained_key = ReclaimObjectKey(*content.as_bytes());
            let selected_before = fs
                .filesystem
                .reclaim_queue
                .lock()
                .unwrap()
                .dequeue_batch(None, 1024)
                .into_iter()
                .find(|(key, _)| *key == retained_key)
                .expect("committed content has a pending reclaim entry");
            for _ in 0..3 {
                fs.tick_background_services().unwrap();
                let selected_after = fs
                    .filesystem
                    .reclaim_queue
                    .lock()
                    .unwrap()
                    .dequeue_batch(None, 1024)
                    .into_iter()
                    .find(|(key, _)| *key == retained_key);
                assert_eq!(
                    selected_after,
                    Some(selected_before),
                    "protected obligation changed"
                );
            }

            // The namespace edit is still private. Read via the committed inode
            // and Pool receipts, not the live namespace or the page cache.
            assert_eq!(fs.selected_committed_root_summary().unwrap(), committed);
            assert!(fs.reclaim_queue_depth() > 0);
            assert_eq!(
                fs.mounted_content_reader()
                    .read_all(record.inode_id, &record)
                    .unwrap(),
                removed
            );
            fs.do_commit().unwrap();
            assert_eq!(fs.reclaim_queue_depth() > 0, snapshot);
            drop(fs);

            let mut fs = open();
            assert_eq!(fs.read_file("/keep").unwrap(), keep);
            assert!(
                matches!(fs.read_file("/drop"), Err(FileSystemError::NotFound {path}) if path == "/drop")
            );
            if snapshot {
                assert!(fs.reclaim_queue_depth() > 0);
                assert_eq!(
                    fs.extract_snapshot_file_from_open_pool("hold", "/drop")
                        .unwrap(),
                    removed
                );
                fs.delete_snapshot("hold").unwrap();
                fs.tick_background_services().unwrap();
            }
            assert_eq!(fs.reclaim_queue_depth(), 0);
            // Logical handoff is not a physical reclaim receipt.
            assert!(fs
                .store
                .pool()
                .raw_primary_store()
                .reclaim_receipts()
                .is_empty());
            drop(fs);
            let fs = open();
            assert_eq!(fs.read_file("/keep").unwrap(), keep);
            assert!(
                matches!(fs.read_file("/drop"), Err(FileSystemError::NotFound {path}) if path == "/drop")
            );
        }
    }

    #[test]
    fn committed_burst_unlinks_drain_local_reclaim_in_one_tick() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = LocalFileSystem::open(root.path()).unwrap();
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.set_max_uncommitted_mutations(1_000)
            .expect("test setup mutation must be admitted");

        for i in 0..180_u64 {
            let path = format!("/drop_{i}");
            fs.create_file(&path, 0o644).expect("create_file");
            fs.write_file(&path, 0, &[i as u8; 1024])
                .expect("write_file");
        }
        fs.do_commit().expect("initial commit");
        assert_eq!(
            fs.reclaim_queue_depth(),
            0,
            "initial create/write commit must not leave reclaim work queued"
        );

        let mut content_keys = Vec::new();
        for i in 0..180_u64 {
            let path = format!("/drop_{i}");
            let record = fs.stat(&path).unwrap();
            let key = fs
                .object_keyspace()
                .content(record.inode_id, record.data_version);
            assert!(fs
                .store
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, key)
                .unwrap()
                .is_some());
            content_keys.push(key);
            fs.unlink(&path).expect("unlink");
        }

        let queued_before_commit = fs.reclaim_queue_depth();
        assert!(
            queued_before_commit > 256,
            "burst unlink should exceed the old per-tick drain cap, got {queued_before_commit}"
        );
        assert!(
            queued_before_commit <= 1024,
            "test setup must stay inside the normal background-service tick budget, got {queued_before_commit}"
        );

        let before = fs.reclaim_stats();
        fs.do_commit().expect("unlink commit");
        let after = fs.reclaim_stats();
        assert_eq!(after.reclaim_queue_entries, 0);
        assert_eq!(after.total_reclaim_drains - before.total_reclaim_drains, 1);
        assert_eq!(
            after.total_reclaim_entries_drained - before.total_reclaim_entries_drained,
            queued_before_commit as u64
        );
        // A drained counter can include already-absent keys. The live content
        // objects observed above must also have lost their current placements.
        for key in content_keys {
            assert!(fs
                .store
                .pool()
                .get_with_current_receipt(DeviceIoClass::Data, key)
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn rename_exchange_swaps_same_directory_files() {
        let (_root, mut fs) = make_test_fs("s5_rename_exchange_same_dir_files").expect("open");
        let left = fs
            .create_file("/left.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create left");
        let right = fs
            .create_file("/right.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create right");
        fs.write_file("/left.txt", 0, b"left").expect("write left");
        fs.write_file("/right.txt", 0, b"right")
            .expect("write right");

        fs.rename_exchange("/left.txt", "/right.txt")
            .expect("rename_exchange");

        assert_eq!(fs.lookup("/left.txt").expect("lookup left"), right.inode_id);
        assert_eq!(
            fs.lookup("/right.txt").expect("lookup right"),
            left.inode_id
        );
        assert_eq!(fs.read_file("/left.txt").expect("read left"), b"right");
        assert_eq!(fs.read_file("/right.txt").expect("read right"), b"left");
    }

    #[test]
    fn rename_exchange_swaps_directory_subtrees() {
        let (_root, mut fs) = make_test_fs("s5_rename_exchange_dirs").expect("open");
        let left_dir = fs
            .create_dir("/left", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create left dir");
        let right_dir = fs
            .create_dir("/right", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create right dir");
        fs.create_file("/left/inside-left.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create left child");
        fs.create_file("/right/inside-right.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create right child");

        fs.rename_exchange("/left", "/right")
            .expect("rename_exchange");

        assert_eq!(fs.lookup("/left").expect("lookup left"), right_dir.inode_id);
        assert_eq!(
            fs.lookup("/right").expect("lookup right"),
            left_dir.inode_id
        );
        assert!(fs.lookup("/left/inside-right.txt").is_ok());
        assert!(fs.lookup("/right/inside-left.txt").is_ok());
        assert!(matches!(
            fs.lookup("/left/inside-left.txt"),
            Err(FileSystemError::NotFound { .. })
        ));
        assert!(matches!(
            fs.lookup("/right/inside-right.txt"),
            Err(FileSystemError::NotFound { .. })
        ));
    }

    #[test]
    fn rename_exchange_swaps_files_across_directories() {
        let (_root, mut fs) = make_test_fs("s5_rename_exchange_cross_dir").expect("open");
        fs.create_dir("/a", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create a");
        fs.create_dir("/b", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create b");
        let alpha = fs
            .create_file("/a/alpha.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create alpha");
        let beta = fs
            .create_file("/b/beta.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create beta");
        fs.write_file("/a/alpha.txt", 0, b"alpha")
            .expect("write alpha");
        fs.write_file("/b/beta.txt", 0, b"beta")
            .expect("write beta");

        fs.rename_exchange("/a/alpha.txt", "/b/beta.txt")
            .expect("rename_exchange");

        assert_eq!(
            fs.lookup("/a/alpha.txt").expect("lookup alpha"),
            beta.inode_id
        );
        assert_eq!(
            fs.lookup("/b/beta.txt").expect("lookup beta"),
            alpha.inode_id
        );
        assert_eq!(fs.read_file("/a/alpha.txt").expect("read alpha"), b"beta");
        assert_eq!(fs.read_file("/b/beta.txt").expect("read beta"), b"alpha");
    }

    #[test]
    fn rename_exchange_same_path_is_noop() {
        let (_root, mut fs) = make_test_fs("s5_rename_exchange_same_path").expect("open");
        let file = fs
            .create_file("/same.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/same.txt", 0, b"same").expect("write");

        fs.rename_exchange("/same.txt", "/same.txt")
            .expect("rename_exchange");

        assert_eq!(fs.lookup("/same.txt").expect("lookup"), file.inode_id);
        assert_eq!(fs.read_file("/same.txt").expect("read"), b"same");
    }

    #[test]
    fn rename_exchange_swaps_file_and_directory() {
        let (_root, mut fs) = make_test_fs("s5_rename_exchange_mixed").expect("open");
        let file = fs
            .create_file("/file.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/file.txt", 0, b"file-data")
            .expect("write file");
        let directory = fs
            .create_dir("/dir", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create dir");
        fs.create_file("/dir/child.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create child");
        fs.write_file("/dir/child.txt", 0, b"child-data")
            .expect("write child");

        fs.rename_exchange("/file.txt", "/dir")
            .expect("exchange file and directory");

        assert_eq!(
            fs.lookup("/file.txt").expect("directory at file name"),
            directory.inode_id
        );
        assert_eq!(fs.lookup("/dir").expect("file at dir name"), file.inode_id);
        assert_eq!(fs.read_file("/dir").expect("read moved file"), b"file-data");
        assert_eq!(
            fs.read_file("/file.txt/child.txt")
                .expect("read moved directory child"),
            b"child-data"
        );
    }

    #[test]
    fn rename_exchange_rejects_missing_source_or_target() {
        let (_root, mut fs) = make_test_fs("s5_rename_exchange_missing").expect("open");
        fs.create_file("/present.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create present");

        assert!(matches!(
            fs.rename_exchange("/missing.txt", "/present.txt"),
            Err(FileSystemError::NotFound { .. })
        ));
        assert!(matches!(
            fs.rename_exchange("/present.txt", "/missing.txt"),
            Err(FileSystemError::NotFound { .. })
        ));
    }
    // ── renameat2 integration tests ────────────────────────────────

    #[test]
    fn renameat2_plain_rename_moves_file() {
        let (_root, mut fs) = make_test_fs("rat2_plain_moves_file").expect("open");
        let src = fs
            .create_file("/src.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create src");
        fs.write_file("/src.txt", 0, b"hello").expect("write src");

        fs.renameat2(
            "/src.txt",
            "/dst.txt",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("renameat2 plain");

        assert!(fs.lookup("/src.txt").is_err());
        assert_eq!(fs.lookup("/dst.txt").expect("lookup dst"), src.inode_id);
        assert_eq!(fs.read_file("/dst.txt").expect("read dst"), b"hello");
    }

    #[test]
    fn renameat2_plain_rename_overwrites_destination() {
        let (_root, mut fs) = make_test_fs("rat2_plain_overwrite").expect("open");
        let old_file = fs
            .create_file("/old", DEFAULT_FILE_PERMISSIONS)
            .expect("create old");
        fs.write_file("/old", 0, b"old-data").expect("write old");
        fs.create_file("/new", DEFAULT_FILE_PERMISSIONS)
            .expect("create new");
        fs.write_file("/new", 0, b"new-data").expect("write new");

        fs.renameat2(
            "/old",
            "/new",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("renameat2 overwrite");

        // After rename, /new should have old's inode (source moves, target
        // is overwritten).
        assert!(fs.lookup("/old").is_err());
        assert_eq!(fs.lookup("/new").expect("lookup new"), old_file.inode_id);
        assert_eq!(fs.read_file("/new").expect("read new"), b"old-data");
    }

    #[test]
    fn renameat2_plain_overwrite_forgets_replaced_inode_state() {
        let (_root, mut fs) = make_test_fs("rat2_plain_overwrite_forgets_inode").expect("open");
        let source = fs
            .create_file("/old", DEFAULT_FILE_PERMISSIONS)
            .expect("create old");
        fs.write_file("/old", 0, b"old-data").expect("write old");
        let replaced = fs
            .create_file("/new", DEFAULT_FILE_PERMISSIONS)
            .expect("create new");
        let chunk_len = crate::constants::content_chunk_size() as usize;
        fs.write_file("/new", 0, &vec![0x5a; chunk_len])
            .expect("write replaced file");
        fs.do_commit().expect("commit setup");

        assert!(
            fs.filesystem
                .state
                .extent_maps
                .lock()
                .unwrap()
                .contains_key(&replaced.inode_id),
            "setup should persist the replaced inode extent map"
        );
        assert!(
            !fs.extent_allocator()
                .lookup_extents(replaced.inode_id.get(), 0, chunk_len as u64)
                .is_empty(),
            "setup should retain a live extent map for the replaced inode"
        );
        assert!(fs.inode(replaced.inode_id).is_ok());

        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.renameat2(
            "/old",
            "/new",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("renameat2 overwrite");

        assert!(fs.lookup("/old").is_err());
        assert_eq!(fs.lookup("/new").expect("lookup new"), source.inode_id);
        assert!(
            !fs.filesystem.state.inodes.contains_key(&replaced.inode_id),
            "overwritten inode record must be removed from live state"
        );
        assert!(
            !fs.filesystem
                .state
                .extent_maps
                .lock()
                .unwrap()
                .contains_key(&replaced.inode_id),
            "overwritten inode extent map must be removed from committed state"
        );
        assert!(
            fs.extent_allocator()
                .lookup_extents(replaced.inode_id.get(), 0, chunk_len as u64)
                .is_empty(),
            "overwritten inode must not retain live extent allocator entries"
        );
        assert!(matches!(
            fs.inode(replaced.inode_id),
            Err(FileSystemError::CorruptState { .. })
        ));
        let entries = fs.reclaim_queue.lock().unwrap().entries();
        assert!(
            entries
                .iter()
                .any(|(_, entry)| entry.family == ReclaimQueueFamily::InodeTombstone),
            "rename-overwrite of a last-link inode must queue an inode tombstone"
        );
    }

    #[test]
    fn renameat2_noreplace_without_destination_succeeds() {
        let (_root, mut fs) = make_test_fs("rat2_noreplace_ok").expect("open");
        let src = fs
            .create_file("/src.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create src");
        fs.write_file("/src.txt", 0, b"data").expect("write src");

        fs.renameat2(
            "/src.txt",
            "/dst.txt",
            crate::namespace::rename::RenameAt2Flags::NOREPLACE,
        )
        .expect("renameat2 NOREPLACE");

        assert!(fs.lookup("/src.txt").is_err());
        assert_eq!(fs.lookup("/dst.txt").expect("lookup dst"), src.inode_id);
        assert_eq!(fs.read_file("/dst.txt").expect("read dst"), b"data");
    }

    #[test]
    fn renameat2_noreplace_rejects_existing_destination() {
        let (_root, mut fs) = make_test_fs("rat2_noreplace_reject").expect("open");
        fs.create_file("/src.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create src");
        fs.create_file("/dst.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create dst");

        let result = fs.renameat2(
            "/src.txt",
            "/dst.txt",
            crate::namespace::rename::RenameAt2Flags::NOREPLACE,
        );

        assert!(matches!(result, Err(FileSystemError::AlreadyExists { .. })));
        // Both files should still exist
        assert!(fs.lookup("/src.txt").is_ok());
        assert!(fs.lookup("/dst.txt").is_ok());
    }

    #[test]
    fn renameat2_noreplace_source_not_found() {
        let (_root, mut fs) = make_test_fs("rat2_noreplace_enoent").expect("open");
        fs.create_file("/dst.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create dst");

        let result = fs.renameat2(
            "/missing.txt",
            "/dst.txt",
            crate::namespace::rename::RenameAt2Flags::NOREPLACE,
        );

        assert!(matches!(result, Err(FileSystemError::NotFound { .. })));
    }

    #[test]
    fn renameat2_exchange_swaps_files_same_directory() {
        let (_root, mut fs) = make_test_fs("rat2_exchange_same_dir").expect("open");
        let left = fs
            .create_file("/left.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create left");
        let right = fs
            .create_file("/right.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create right");
        fs.write_file("/left.txt", 0, b"left").expect("write left");
        fs.write_file("/right.txt", 0, b"right")
            .expect("write right");

        fs.renameat2(
            "/left.txt",
            "/right.txt",
            crate::namespace::rename::RenameAt2Flags::EXCHANGE,
        )
        .expect("renameat2 exchange");

        assert_eq!(fs.lookup("/left.txt").expect("lookup left"), right.inode_id);
        assert_eq!(
            fs.lookup("/right.txt").expect("lookup right"),
            left.inode_id
        );
        assert_eq!(fs.read_file("/left.txt").expect("read left"), b"right");
        assert_eq!(fs.read_file("/right.txt").expect("read right"), b"left");
    }

    #[test]
    fn renameat2_exchange_swaps_directories() {
        let (_root, mut fs) = make_test_fs("rat2_exchange_dirs").expect("open");
        let left_dir = fs
            .create_dir("/left", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create left dir");
        let right_dir = fs
            .create_dir("/right", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create right dir");
        fs.create_file("/left/child.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create left child");
        fs.create_file("/right/child.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create right child");

        fs.renameat2(
            "/left",
            "/right",
            crate::namespace::rename::RenameAt2Flags::EXCHANGE,
        )
        .expect("renameat2 exchange dirs");

        assert_eq!(fs.lookup("/left").expect("lookup left"), right_dir.inode_id);
        assert_eq!(
            fs.lookup("/right").expect("lookup right"),
            left_dir.inode_id
        );
        // Child entries moved with their parent directories
        assert!(fs.lookup("/left/child.txt").is_ok());
        assert!(fs.lookup("/right/child.txt").is_ok());
    }

    #[test]
    fn renameat2_exchange_swaps_mixed_types_across_parents_and_reopens() {
        let (root, mut fs) = make_test_fs("rat2_exchange_mixed_cross").expect("open");
        fs.create_dir("/left", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create left parent");
        fs.create_dir("/right", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create right parent");
        let file = fs
            .create_file("/left/file", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/left/file", 0, b"file-data")
            .expect("write file");
        let tree = fs
            .create_dir("/right/tree", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create tree");
        fs.create_file("/right/tree/child", DEFAULT_FILE_PERMISSIONS)
            .expect("create tree child");
        fs.write_file("/right/tree/child", 0, b"child-data")
            .expect("write tree child");
        let left_nlink = fs.stat("/left").expect("stat left").nlink;
        let right_nlink = fs.stat("/right").expect("stat right").nlink;

        fs.renameat2(
            "/left/file",
            "/right/tree",
            crate::namespace::rename::RenameAt2Flags::EXCHANGE,
        )
        .expect("cross-parent mixed exchange");

        assert_eq!(
            fs.lookup("/left/file").expect("tree at file name"),
            tree.inode_id
        );
        assert_eq!(
            fs.lookup("/right/tree").expect("file at tree name"),
            file.inode_id
        );
        assert_eq!(
            fs.stat("/left").expect("stat left after exchange").nlink,
            left_nlink + 1
        );
        assert_eq!(
            fs.stat("/right").expect("stat right after exchange").nlink,
            right_nlink - 1
        );
        assert_eq!(
            fs.read_file("/right/tree").expect("read moved file"),
            b"file-data"
        );
        assert_eq!(
            fs.read_file("/left/file/child")
                .expect("read moved tree child"),
            b"child-data"
        );

        drop(fs);
        let reopened = LocalFileSystem::open(&root).expect("reopen filesystem");
        assert_eq!(
            reopened
                .read_file("/right/tree")
                .expect("read moved file after reopen"),
            b"file-data"
        );
        assert_eq!(
            reopened
                .read_file("/left/file/child")
                .expect("read moved tree child after reopen"),
            b"child-data"
        );
    }

    #[test]
    fn renameat2_exchange_rejects_missing_source() {
        let (_root, mut fs) = make_test_fs("rat2_exchange_missing_src").expect("open");
        fs.create_file("/present.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create present");

        let result = fs.renameat2(
            "/missing.txt",
            "/present.txt",
            crate::namespace::rename::RenameAt2Flags::EXCHANGE,
        );

        assert!(matches!(result, Err(FileSystemError::NotFound { .. })));
    }

    #[test]
    fn renameat2_exchange_rejects_missing_destination() {
        let (_root, mut fs) = make_test_fs("rat2_exchange_missing_dst").expect("open");
        fs.create_file("/present.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create present");

        let result = fs.renameat2(
            "/present.txt",
            "/missing.txt",
            crate::namespace::rename::RenameAt2Flags::EXCHANGE,
        );

        assert!(matches!(result, Err(FileSystemError::NotFound { .. })));
    }

    #[test]
    fn renameat2_exchange_same_path_is_noop() {
        let (_root, mut fs) = make_test_fs("rat2_exchange_same_path").expect("open");
        let file = fs
            .create_file("/same.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/same.txt", 0, b"same").expect("write");

        fs.renameat2(
            "/same.txt",
            "/same.txt",
            crate::namespace::rename::RenameAt2Flags::EXCHANGE,
        )
        .expect("renameat2 exchange same path");

        assert_eq!(fs.lookup("/same.txt").expect("lookup"), file.inode_id);
        assert_eq!(fs.read_file("/same.txt").expect("read"), b"same");
    }

    #[test]
    fn renameat2_plain_same_path_is_noop() {
        let (_root, mut fs) = make_test_fs("rat2_plain_same_path").expect("open");
        let file = fs
            .create_file("/same.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.write_file("/same.txt", 0, b"data").expect("write");

        fs.renameat2(
            "/same.txt",
            "/same.txt",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("renameat2 plain same path");

        assert_eq!(fs.lookup("/same.txt").expect("lookup"), file.inode_id);
        assert_eq!(fs.read_file("/same.txt").expect("read"), b"data");
    }

    #[test]
    fn renameat2_survives_reopen_persistence_roundtrip() {
        let (root, mut fs) = make_test_fs("rat2_persistence_roundtrip").expect("open");
        fs.create_file("/alpha", DEFAULT_FILE_PERMISSIONS)
            .expect("create alpha");
        fs.write_file("/alpha", 0, b"persisted")
            .expect("write alpha");
        fs.create_file("/beta", DEFAULT_FILE_PERMISSIONS)
            .expect("create beta");
        fs.write_file("/beta", 0, b"old-beta").expect("write beta");

        fs.renameat2(
            "/alpha",
            "/beta",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("renameat2");

        drop(fs);

        // Reopen and verify
        let fs2 = LocalFileSystem::open(&root).expect("reopen");
        assert!(fs2.lookup("/alpha").is_err());
        assert_eq!(
            fs2.read_file("/beta").expect("read beta after reopen"),
            b"persisted"
        );
    }

    #[test]
    fn renameat2_exchange_survives_reopen_persistence_roundtrip() {
        let (root, mut fs) = make_test_fs("rat2_exchange_persistence").expect("open");
        fs.create_file("/x", DEFAULT_FILE_PERMISSIONS)
            .expect("create x");
        fs.write_file("/x", 0, b"x-data").expect("write x");
        fs.create_file("/y", DEFAULT_FILE_PERMISSIONS)
            .expect("create y");
        fs.write_file("/y", 0, b"y-data").expect("write y");

        fs.renameat2(
            "/x",
            "/y",
            crate::namespace::rename::RenameAt2Flags::EXCHANGE,
        )
        .expect("renameat2 exchange");

        drop(fs);

        let fs2 = LocalFileSystem::open(&root).expect("reopen");
        assert_eq!(fs2.read_file("/x").expect("read x after reopen"), b"y-data");
        assert_eq!(fs2.read_file("/y").expect("read y after reopen"), b"x-data");
    }

    #[test]
    fn renameat2_moves_directory_across_parents() {
        let (_root, mut fs) = make_test_fs("rat2_move_dir_across").expect("open");
        fs.create_dir("/a", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create a");
        fs.create_dir("/b", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create b");
        let child = fs
            .create_file("/a/child.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create child");
        fs.write_file("/a/child.txt", 0, b"child-data")
            .expect("write child");

        fs.renameat2(
            "/a/child.txt",
            "/b/child.txt",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("renameat2 cross-dir");

        assert!(fs.lookup("/a/child.txt").is_err());
        assert_eq!(
            fs.lookup("/b/child.txt").expect("lookup child"),
            child.inode_id
        );
        assert_eq!(
            fs.read_file("/b/child.txt").expect("read child"),
            b"child-data"
        );
    }

    #[test]
    fn namespace_mutations_advance_parent_mtime_and_ctime() {
        let (_root, mut fs) = make_test_fs("s5_parent_dir_timestamp_churn").expect("open");
        fs.create_dir("/work", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create work dir");

        let before_create = fs.stat("/work").expect("stat work").posix_time;
        fs.create_file("/work/file", DEFAULT_FILE_PERMISSIONS)
            .expect("create child file");
        let after_create = fs.stat("/work").expect("stat work after create").posix_time;
        assert_parent_metadata_time_advanced(before_create, after_create, "create");

        fs.create_dir("/work/subdir", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create child dir");
        let after_mkdir = fs.stat("/work").expect("stat work after mkdir").posix_time;
        assert_parent_metadata_time_advanced(after_create, after_mkdir, "mkdir");

        let before_link_inode = fs.stat("/work/file").expect("stat file before link");
        fs.link_file("/work/file", "/work/file.link")
            .expect("link child file");
        let after_link = fs.stat("/work").expect("stat work after link").posix_time;
        assert_parent_metadata_time_advanced(after_mkdir, after_link, "link");
        let after_link_inode = fs.stat("/work/file").expect("stat file after link");
        assert!(
            after_link_inode.posix_time.ctime_ns > before_link_inode.posix_time.ctime_ns,
            "hard link must advance linked inode ctime"
        );

        fs.unlink("/work/file").expect("unlink original");
        let after_unlink = fs.stat("/work").expect("stat work after unlink").posix_time;
        assert_parent_metadata_time_advanced(after_link, after_unlink, "unlink");
        let after_unlink_inode = fs.stat("/work/file.link").expect("stat link after unlink");
        assert!(
            after_unlink_inode.posix_time.ctime_ns > after_link_inode.posix_time.ctime_ns,
            "unlink of one hard link must advance remaining inode ctime"
        );

        fs.renameat2(
            "/work/file.link",
            "/work/file.renamed",
            crate::namespace::rename::RenameAt2Flags::EMPTY,
        )
        .expect("rename linked file");
        let after_rename = fs.stat("/work").expect("stat work after rename").posix_time;
        assert_parent_metadata_time_advanced(after_unlink, after_rename, "rename");
        let after_rename_inode = fs
            .stat("/work/file.renamed")
            .expect("stat renamed file after rename");
        assert!(
            after_rename_inode.posix_time.ctime_ns > after_unlink_inode.posix_time.ctime_ns,
            "rename must advance moved inode ctime"
        );
    }

    #[test]
    fn link_file_creates_second_name_for_same_inode() {
        let (_root, mut fs) = make_test_fs("s5_link_file_basic").expect("open");
        let original = fs
            .create_file("/original.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create original");
        fs.write_file("/original.txt", 0, b"shared")
            .expect("write original");

        let linked = fs
            .link_file("/original.txt", "/linked.txt")
            .expect("link file");

        assert_eq!(linked.inode_id, original.inode_id);
        assert_eq!(fs.stat("/original.txt").expect("stat original").nlink, 2);
        assert_eq!(fs.stat("/linked.txt").expect("stat linked").nlink, 2);
        assert_eq!(fs.read_file("/linked.txt").expect("read linked"), b"shared");
    }

    #[test]
    fn link_file_survives_original_unlink_until_last_link_is_removed() {
        let (_root, mut fs) = make_test_fs("s5_link_file_unlink_lifecycle").expect("open");
        fs.create_file("/original.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create original");
        fs.write_file("/original.txt", 0, b"payload")
            .expect("write original");
        fs.link_file("/original.txt", "/linked.txt")
            .expect("link file");

        fs.unlink("/original.txt").expect("unlink original");

        assert_eq!(
            fs.read_file("/linked.txt").expect("read linked"),
            b"payload"
        );
        assert_eq!(fs.stat("/linked.txt").expect("stat linked").nlink, 1);
        assert!(fs.orphan_index.lock().unwrap().is_empty());

        fs.unlink("/linked.txt").expect("unlink linked");
        assert!(fs.orphan_index.lock().unwrap().is_empty());
        assert!(fs.stat("/linked.txt").is_err());
    }

    #[test]
    fn link_file_rejects_directory_source() {
        let (_root, mut fs) = make_test_fs("s5_link_file_rejects_dir").expect("open");
        fs.create_dir("/dir", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create dir");

        assert!(matches!(
            fs.link_file("/dir", "/dir-link"),
            Err(FileSystemError::Unsupported {
                operation: "hard link",
                ..
            })
        ));
    }

    #[test]
    fn link_file_rejects_existing_target_name() {
        let (_root, mut fs) = make_test_fs("s5_link_file_existing_target").expect("open");
        fs.create_file("/source.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create source");
        fs.create_file("/target.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create target");

        assert!(matches!(
            fs.link_file("/source.txt", "/target.txt"),
            Err(FileSystemError::AlreadyExists { .. })
        ));
    }

    #[test]
    fn link_file_rejects_missing_source() {
        let (_root, mut fs) = make_test_fs("s5_link_file_missing_source").expect("open");

        assert!(matches!(
            fs.link_file("/missing.txt", "/target.txt"),
            Err(FileSystemError::NotFound { .. })
        ));
    }

    #[test]
    fn link_file_across_directories() {
        let (_root, mut fs) = make_test_fs("s5_link_file_cross_dir").expect("open");
        fs.create_dir("/src", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create src dir");
        fs.create_dir("/dst", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create dst dir");
        let original = fs
            .create_file("/src/data.bin", DEFAULT_FILE_PERMISSIONS)
            .expect("create original");
        fs.write_file("/src/data.bin", 0, b"cross-directory payload")
            .expect("write original");

        let linked = fs
            .link_file("/src/data.bin", "/dst/alias.bin")
            .expect("cross-dir hard link");

        assert_eq!(linked.inode_id, original.inode_id);
        assert_eq!(fs.stat("/src/data.bin").expect("stat src").nlink, 2);
        assert_eq!(fs.stat("/dst/alias.bin").expect("stat dst").nlink, 2);
        assert_eq!(
            fs.read_file("/dst/alias.bin").expect("read alias"),
            b"cross-directory payload"
        );
        // Unlink original; alias still reachable and content intact.
        fs.unlink("/src/data.bin").expect("unlink original");
        assert_eq!(
            fs.stat("/dst/alias.bin")
                .expect("stat alias after unlink")
                .nlink,
            1
        );
        assert_eq!(
            fs.read_file("/dst/alias.bin")
                .expect("read alias after unlink"),
            b"cross-directory payload"
        );
    }

    #[test]
    fn link_file_to_self_rejected() {
        let (_root, mut fs) = make_test_fs("s5_link_file_self").expect("open");
        fs.create_file("/self.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");

        let result = fs.link_file("/self.txt", "/self.txt");
        assert!(result.is_err(), "hard link to self must fail");
    }

    #[test]
    fn link_file_nlink_overflow_rejected() {
        let (_root, mut fs) = make_test_fs("s5_link_file_overflow").expect("open");
        let original = fs
            .create_file("/overflow.dat", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");

        // Force nlink to u32::MAX to trigger the EMLINK guard.
        Arc::make_mut(&mut fs.filesystem.state.inodes)
            .get_mut(&original.inode_id)
            .expect("inode must exist")
            .nlink = u32::MAX;

        assert!(matches!(
            fs.link_file("/overflow.dat", "/new_link.dat"),
            Err(FileSystemError::Unsupported {
                operation: "hard link",
                ..
            })
        ));
    }

    #[test]
    fn symlink_create_and_read_round_trip_target() {
        let (_root, mut fs) = make_test_fs("s5_symlink_round_trip").expect("open");

        let link = fs
            .create_symlink("/link", b"../target")
            .expect("create symlink");

        assert_eq!(link.kind(), NodeKind::Symlink);
        assert_eq!(link.size, 9);
        assert_eq!(
            fs.read_symlink("/link").expect("read symlink"),
            b"../target"
        );
    }

    #[test]
    fn symlink_read_rejects_regular_file_and_directory() {
        let (_root, mut fs) = make_test_fs("s5_symlink_read_rejects_non_symlink").expect("open");
        fs.create_file("/file.txt", DEFAULT_FILE_PERMISSIONS)
            .expect("create file");
        fs.create_dir("/dir", DEFAULT_DIRECTORY_PERMISSIONS)
            .expect("create dir");

        assert!(matches!(
            fs.read_symlink("/file.txt"),
            Err(FileSystemError::NotFile {
                kind: NodeKind::File,
                ..
            })
        ));
        assert!(matches!(
            fs.read_symlink("/dir"),
            Err(FileSystemError::NotFile {
                kind: NodeKind::Dir,
                ..
            })
        ));
    }

    #[test]
    fn symlink_create_accepts_empty_target() {
        let (_root, mut fs) = make_test_fs("s5_symlink_empty_target").expect("open");

        let link = fs
            .create_symlink("/empty-link", b"")
            .expect("create symlink");

        assert_eq!(link.kind(), NodeKind::Symlink);
        assert_eq!(link.size, 0);
        assert_eq!(fs.read_symlink("/empty-link").expect("read symlink"), b"");
    }

    #[test]
    fn symlink_create_and_read_long_target() {
        let (_root, mut fs) = make_test_fs("s5_symlink_long_target").expect("open");
        let target = vec![b'a'; 1024];

        let link = fs
            .create_symlink("/long-link", &target)
            .expect("create symlink");

        assert_eq!(link.kind(), NodeKind::Symlink);
        assert_eq!(link.size, target.len() as u64);
        assert_eq!(fs.read_symlink("/long-link").expect("read symlink"), target);
    }
    // ── xattr remove_all and inode teardown tests ───────────────────────────

    #[test]
    fn xattrs_remove_all_clears_all_xattrs() {
        let (_root, mut fs) = make_test_fs("xra_clear").expect("open");
        fs.create_file("/f", 0o644).expect("create");
        fs.set_xattr("/f", b"user.a", b"1", 0).unwrap();
        fs.set_xattr("/f", b"user.b", b"2", 0).unwrap();
        fs.set_xattr("/f", b"user.c", b"3", 0).unwrap();

        fs.remove_all_xattrs("/f").unwrap();

        let list = fs.list_xattr("/f").unwrap();
        assert!(
            list.is_empty(),
            "list_xattr should be empty after remove_all_xattrs"
        );
        assert!(fs.get_xattr("/f", b"user.a").unwrap().is_none());
        assert!(fs.get_xattr("/f", b"user.b").unwrap().is_none());
        assert!(fs.get_xattr("/f", b"user.c").unwrap().is_none());
    }

    #[test]
    fn xattrs_remove_all_is_idempotent() {
        let (_root, mut fs) = make_test_fs("xra_idem").expect("open");
        fs.create_file("/f", 0o644).expect("create");

        // Removing from an inode with no xattrs should succeed.
        fs.remove_all_xattrs("/f").unwrap();
        // Twice should also succeed.
        fs.remove_all_xattrs("/f").unwrap();

        let list = fs.list_xattr("/f").unwrap();
        assert!(list.is_empty());
    }

    #[test]
    fn set_empty_default_acl_removes_default_acl() {
        let (_root, mut fs) = make_test_fs("xra_empty_default_acl").expect("open");
        fs.create_dir("/d", 0o755).expect("create dir");
        let default_acl = tidefs_posix_acl::minimal_access_acl_from_mode(0o750);
        let encoded_default_acl = tidefs_posix_acl::encode_posix_acl_xattr(&default_acl);
        fs.set_xattr("/d", b"system.posix_acl_default", &encoded_default_acl, 0)
            .expect("set default ACL");

        let empty_default_acl = tidefs_posix_acl::encode_posix_acl_xattr(&[]);
        fs.set_xattr("/d", b"system.posix_acl_default", &empty_default_acl, 0)
            .expect("empty default ACL removes xattr");

        assert!(fs
            .get_xattr("/d", b"system.posix_acl_default")
            .unwrap()
            .is_none());
    }

    #[test]
    fn xattrs_cleared_on_unlink() {
        let (_root, mut fs) = make_test_fs("xra_unlink").expect("open");
        fs.create_file("/f", 0o644).expect("create");
        fs.set_xattr("/f", b"user.orphan", b"val", 0).unwrap();

        fs.unlink("/f").unwrap();

        // Inode is gone, so list_xattr should fail with NotFound.
        assert!(matches!(
            fs.list_xattr("/f"),
            Err(FileSystemError::NotFound { .. })
        ));
    }

    #[test]
    fn xattrs_cleared_on_remove_dir() {
        let (_root, mut fs) = make_test_fs("xra_rmdir").expect("open");
        fs.create_dir("/d", 0o755).expect("create dir");
        fs.set_xattr("/d", b"user.dirattr", b"val", 0).unwrap();

        fs.remove_dir("/d").unwrap();

        assert!(matches!(
            fs.list_xattr("/d"),
            Err(FileSystemError::NotFound { .. })
        ));
    }

    #[test]
    fn xattrs_survive_truncate_to_zero() {
        let (_root, mut fs) = make_test_fs("xra_truncate_zero").expect("open");
        fs.create_file("/f", 0o644).expect("create");
        fs.write_file("/f", 0, b"payload").expect("write");
        fs.set_xattr("/f", b"user.truncated", b"old", 0).unwrap();

        let truncated = fs.truncate_file("/f", 0).expect("truncate");

        assert_eq!(truncated.size, 0);
        assert_eq!(fs.list_xattr("/f").unwrap(), b"user.truncated\0");
        assert_eq!(
            fs.get_xattr("/f", b"user.truncated").unwrap(),
            Some(b"old".to_vec())
        );
        fs.set_xattr("/f", b"user.current", b"new", 0).unwrap();
        assert_eq!(
            fs.get_xattr("/f", b"user.current").unwrap(),
            Some(b"new".to_vec())
        );
    }

    #[test]
    fn xattrs_survive_nonzero_truncate() {
        let (_root, mut fs) = make_test_fs("xra_truncate_nonzero").expect("open");
        fs.create_file("/f", 0o644).expect("create");
        fs.write_file("/f", 0, b"payload").expect("write");
        fs.set_xattr("/f", b"user.kept", b"value", 0).unwrap();

        fs.truncate_file("/f", 4).expect("truncate");

        assert_eq!(
            fs.get_xattr("/f", b"user.kept").unwrap(),
            Some(b"value".to_vec())
        );
    }

    #[test]
    fn xattrs_on_symlink_inode_roundtrip() {
        let (_root, mut fs) = make_test_fs("xra_symlink").expect("open");
        let link = fs.create_symlink("/link", b"target").expect("symlink");

        fs.set_xattr_by_inode(link.inode_id, b"user.link", b"symlink", 0)
            .unwrap();

        assert_eq!(
            fs.get_xattr_by_inode(link.inode_id, b"user.link").unwrap(),
            Some(b"symlink".to_vec())
        );
        assert_eq!(
            fs.list_xattr_by_inode(link.inode_id).unwrap(),
            b"user.link\0"
        );
        fs.remove_xattr_by_inode(link.inode_id, b"user.link")
            .unwrap();
        assert!(fs
            .get_xattr_by_inode(link.inode_id, b"user.link")
            .unwrap()
            .is_none());
    }

    fn insert_special_xattr_inode(
        fs: &mut LocalFileSystem,
        path_name: &[u8],
        kind: NodeKind,
        mode_type: u32,
        permissions: u32,
        rdev: u32,
    ) -> InodeId {
        let inode_id = fs.next_inode_id();
        let generation = Generation::new(fs.generation().saturating_add(1).max(1));
        let mode = mode_type | permissions;
        let record = InodeRecord {
            dir_storage_kind: 0,
            inode_id,
            generation,
            facets: kind.to_facets(),
            mode,
            uid: 0,
            gid: 0,
            nlink: 1,
            size: 0,
            data_version: generation.get(),
            metadata_version: generation.get(),
            posix_time: crate::types::PosixTimeRecord::now(),
            xattr_storage_kind: 0,
            xattrs: std::collections::BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
            rdev,
        };
        fs.insert_inode_at(inode_id, record)
            .expect("insert explicit inode");
        fs.insert_dir_entry(
            ROOT_INODE_ID,
            path_name.to_vec(),
            NamespaceEntry {
                name: path_name.to_vec(),
                inode_id,
                generation,
                facets: kind.to_facets(),
                mode,
            },
        )
        .expect("insert special node");
        inode_id
    }

    #[test]
    fn xattrs_on_device_inode_roundtrip() {
        let (_root, mut fs) = make_test_fs("xra_device").expect("open");
        let inode_id = insert_special_xattr_inode(
            &mut fs,
            b"null",
            NodeKind::CharDev,
            tidefs_types_vfs_core::S_IFCHR,
            0o666,
            0x0103,
        );

        assert_eq!(fs.stat("/null").unwrap().kind(), NodeKind::CharDev);
        fs.set_xattr("/null", b"user.device", b"dev", 0).unwrap();

        assert_eq!(
            fs.get_xattr("/null", b"user.device").unwrap(),
            Some(b"dev".to_vec())
        );
        assert_eq!(
            fs.get_xattr_by_inode(inode_id, b"user.device").unwrap(),
            Some(b"dev".to_vec())
        );
        fs.remove_xattr("/null", b"user.device").unwrap();
        assert!(fs.get_xattr("/null", b"user.device").unwrap().is_none());
    }

    #[test]
    fn xattrs_do_not_survive_manual_inode_number_reuse() {
        let (_root, mut fs) = make_test_fs("xra_inode_reuse").expect("open");
        let old = fs.create_file("/old", 0o644).expect("create old");
        fs.set_xattr("/old", b"user.old", b"stale", 0).unwrap();
        fs.unlink("/old").expect("unlink old");

        let generation = Generation::new(fs.generation().saturating_add(1).max(1));
        let record = InodeRecord {
            dir_storage_kind: 0,
            inode_id: old.inode_id,
            generation,
            facets: NodeKind::File.to_facets(),
            mode: tidefs_types_vfs_core::S_IFREG | 0o644,
            uid: 0,
            gid: 0,
            nlink: 1,
            size: 0,
            data_version: generation.get(),
            metadata_version: generation.get(),
            posix_time: crate::types::PosixTimeRecord::now(),
            xattr_storage_kind: 0,
            xattrs: std::collections::BTreeMap::new(),
            dir_rev: 0,
            subtree_rev: 0,
            rdev: 0,
        };
        fs.insert_inode_at(old.inode_id, record)
            .expect("replace explicit inode");
        fs.insert_dir_entry(
            ROOT_INODE_ID,
            b"new".to_vec(),
            NamespaceEntry {
                name: b"new".to_vec(),
                inode_id: old.inode_id,
                generation,
                facets: NodeKind::File.to_facets(),
                mode: tidefs_types_vfs_core::S_IFREG | 0o644,
            },
        )
        .expect("insert reused inode");

        assert!(fs.list_xattr("/new").unwrap().is_empty());
        assert!(fs.get_xattr("/new", b"user.old").unwrap().is_none());
        fs.set_xattr("/new", b"user.new", b"current", 0).unwrap();
        assert_eq!(
            fs.get_xattr("/new", b"user.new").unwrap(),
            Some(b"current".to_vec())
        );
    }

    #[test]
    fn xattr_owner_generation_guard_rejects_stale_record() {
        let (_root, mut fs) = make_test_fs("xra_generation_guard").expect("open");
        let record = fs.create_file("/f", 0o644).expect("create");
        let old_generation = record.generation;
        Arc::make_mut(&mut fs.filesystem.state.inodes)
            .get_mut(&record.inode_id)
            .expect("inode")
            .generation = Generation::new(old_generation.get().saturating_add(1));

        assert!(matches!(
            fs.ensure_xattr_owner_generation(record.inode_id, old_generation, "/f"),
            Err(FileSystemError::CorruptState { reason })
                if reason.contains("xattr inode generation")
        ));
    }

    #[test]
    fn inode_resolved_unlink_and_rmdir_ignore_diagnostic_path() {
        let (_root, mut fs) = make_test_fs("inode_resolved_remove").expect("open");
        fs.create_dir("/parent", 0o755).expect("create parent");
        fs.create_file("/parent/file", 0o644).expect("create file");
        fs.create_dir("/parent/empty", 0o755).expect("create dir");
        let parent = fs.stat("/parent").expect("stat parent").inode_id;

        fs.unlink_child_by_inode(parent, b"file", "not-an-absolute-file-path")
            .expect("unlink by parent inode");
        fs.remove_dir_child_by_inode(parent, b"empty", "not-an-absolute-dir-path")
            .expect("rmdir by parent inode");

        assert!(matches!(
            fs.stat("/parent/file"),
            Err(FileSystemError::NotFound { .. })
        ));
        assert!(matches!(
            fs.stat("/parent/empty"),
            Err(FileSystemError::NotFound { .. })
        ));
    }

    #[test]
    fn xattrs_preserved_on_multilinked_unlink() {
        let (_root, mut fs) = make_test_fs("xra_multilink").expect("open");
        let inode = fs.create_file("/a", 0o644).expect("create a");
        fs.set_xattr("/a", b"user.shared", b"val", 0).unwrap();
        fs.link_file("/a", "/b").expect("link");

        // Unlink /a; /b still holds a link, so inode + xattrs survive.
        fs.unlink("/a").unwrap();

        assert_eq!(
            fs.get_xattr("/b", b"user.shared").unwrap(),
            Some(b"val".to_vec())
        );
        // Verify nlink is correct.
        let record = fs.inode(inode.inode_id).unwrap();
        assert_eq!(record.nlink, 1);
    }

    #[test]
    fn xattrs_roundtrip_set_list_remove_all() {
        let (_root, mut fs) = make_test_fs("xra_roundtrip").expect("open");
        fs.create_file("/f", 0o644).expect("create");

        // Set some xattrs.
        fs.set_xattr("/f", b"user.alpha", b"alpha-value", 0)
            .unwrap();
        fs.set_xattr("/f", b"user.beta", b"beta-value", 0).unwrap();

        // List reflects both.
        let raw = fs.list_xattr("/f").unwrap();
        let names: Vec<&[u8]> = raw.split(|b| *b == 0).filter(|s| !s.is_empty()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&b"user.alpha".as_slice()));
        assert!(names.contains(&b"user.beta".as_slice()));

        // Get matches set.
        assert_eq!(
            fs.get_xattr("/f", b"user.alpha").unwrap(),
            Some(b"alpha-value".to_vec())
        );

        // Remove all.
        fs.remove_all_xattrs("/f").unwrap();

        // Verify empty.
        assert!(fs.list_xattr("/f").unwrap().is_empty());
        assert!(fs.get_xattr("/f", b"user.alpha").unwrap().is_none());
        assert!(fs.get_xattr("/f", b"user.beta").unwrap().is_none());

        // Re-set after remove_all works.
        fs.set_xattr("/f", b"user.gamma", b"new", 0).unwrap();
        assert_eq!(
            fs.get_xattr("/f", b"user.gamma").unwrap(),
            Some(b"new".to_vec())
        );
    }

    #[test]
    fn xattrs_removed_on_rename_overwrite() {
        let (_root, mut fs) = make_test_fs("xra_rename_ow").expect("open");
        fs.create_file("/src", 0o644).expect("create src");
        fs.write_file("/src", 0, b"src-data").expect("write src");
        fs.set_xattr("/src", b"user.srcattr", b"val", 0).unwrap();
        fs.create_file("/dst", 0o644).expect("create dst");
        fs.write_file("/dst", 0, b"dst-data").expect("write dst");
        fs.set_xattr("/dst", b"user.dstatt", b"old", 0).unwrap();

        // Rename /src over /dst — /dst inode is deleted.
        fs.rename("/src", "/dst", false).unwrap();

        // /src is gone.
        assert!(matches!(
            fs.list_xattr("/src"),
            Err(FileSystemError::NotFound { .. })
        ));
        // /dst has src content and src xattrs.
        assert_eq!(fs.read_file("/dst").unwrap(), b"src-data");
        assert_eq!(
            fs.get_xattr("/dst", b"user.srcattr").unwrap(),
            Some(b"val".to_vec())
        );
        // /dst old xattrs should be gone.
        assert!(fs.get_xattr("/dst", b"user.dstatt").unwrap().is_none());
    }

    #[test]
    fn open_reclaims_orphans_after_crash() {
        let root = std::env::temp_dir().join("oi_test_crash_recover");
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        // First session: create + unlink, orphaning an inode.
        {
            let mut fs = LocalFileSystem::open(&root).expect("open");
            let inode_rec = fs.create_file("/doomed", 0o644).expect("create_file");
            fs.unlink_child_retaining_inode(ROOT_INODE_ID, b"doomed", "/doomed")
                .expect("unlink with an open reference");
            assert!(!fs.orphan_index.lock().unwrap().is_empty());
            assert!(
                fs.orphan_index
                    .lock()
                    .unwrap()
                    .contains(inode_rec.inode_id.0),
                "unlinked inode should be in orphan index"
            );
        } // Drop fs here, simulating kill -9 (no clean shutdown).
          // Re-open; cleanup_orphans() is called synchronously inside open().
        let fs2 = LocalFileSystem::open(&root).expect("reopen");
        assert!(
            fs2.orphan_index.lock().unwrap().is_empty(),
            "orphan index should be empty after crash recovery on open"
        );
        drop(fs2);
        let _ = std::fs::remove_dir_all(&root);
    }

    // -- orphan replay watermark integration tests --

    /// Verify that after a crash, the orphan index entries are cleaned
    /// up on reopen (full pipeline: insert -> crash -> replay -> reclaim).
    #[test]
    fn watermark_pipeline_insert_crash_recover() {
        let root = std::env::temp_dir().join("oi_wm_pipeline");
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        {
            let mut fs = LocalFileSystem::open(&root).expect("open");
            for i in 1..=5u64 {
                let path = format!("/file_{i}");
                fs.create_file(&path, 0o644).expect("create_file");
                fs.unlink_child_retaining_inode(ROOT_INODE_ID, &path.as_bytes()[1..], &path)
                    .expect("unlink with an open reference");
            }
            assert_eq!(fs.orphan_index.lock().unwrap().len(), 5);
        }
        let fs2 = LocalFileSystem::open(&root).expect("reopen");
        assert!(fs2.orphan_index.lock().unwrap().is_empty());
        drop(fs2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Verify multiple unlink-then-crash recovery at scale.
    #[test]
    fn multiple_orphans_survive_crash_recovery() {
        let root = std::env::temp_dir().join("oi_wm_multi");
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        let count = 10u64;
        {
            let mut fs = LocalFileSystem::open(&root).expect("open");
            // Keep this recovery case deterministic: the production scheduler
            // may otherwise reclaim part of the orphan set while a loaded
            // test process is still constructing it. Reopen below owns the
            // reclamation boundary this test is meant to exercise.
            fs.stop_background_scheduler();
            for i in 1..=count {
                let path = format!("/orphan_{i}");
                fs.create_file(&path, 0o644).expect("create_file");
                fs.unlink_child_retaining_inode(ROOT_INODE_ID, &path.as_bytes()[1..], &path)
                    .expect("unlink with an open reference");
            }
            assert_eq!(fs.orphan_index.lock().unwrap().len(), count as usize);
        }
        let fs2 = LocalFileSystem::open(&root).expect("reopen");
        assert!(fs2.orphan_index.lock().unwrap().is_empty());
        drop(fs2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Verify a committed zero-link inode is reconstructed as an orphan and
    /// reclaimed before reopen accepts I/O.
    #[test]
    fn committed_zero_link_inode_is_reclaimed_on_reopen() {
        let root = std::env::temp_dir().join("oi_wm_persist");
        if root.exists() {
            let _ = std::fs::remove_dir_all(&root);
        }
        let inode_id;
        {
            let mut fs = LocalFileSystem::open(&root).expect("open");
            let record = fs
                .create_unlinked_regular_file(
                    ROOT_INODE_ID,
                    tidefs_types_vfs_core::S_IFREG | 0o600,
                    1000,
                    1000,
                    BTreeMap::new(),
                )
                .expect("create committed zero-link inode");
            inode_id = record.inode_id;
            assert_eq!(record.nlink, 0);
            assert!(fs.filesystem.state.inodes.contains_key(&inode_id));
            fs.do_commit().expect("commit");
            assert_eq!(fs.orphan_index.lock().unwrap().len(), 1);
        }
        let fs2 = LocalFileSystem::open(&root).expect("reopen");
        assert!(!fs2.state.inodes.contains_key(&inode_id));
        assert!(fs2.orphan_index.lock().unwrap().is_empty());
        drop(fs2);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ── MountedMetadataFallbackAuthority focused tests ────────────────────
    // Verify that lazy inode/directory recovery reads route through the
    // MountedMetadataFallbackAuthority and preserve existing error semantics.

    #[test]
    fn mounted_metadata_fallback_inode_record_only_loads_after_reopen() {
        let (root, mut fs) = make_test_fs("mmfb_inode_ro_reopen").expect("open");
        let record = fs.create_file("/testfile", 0o644).expect("create_file");
        let inode_id = record.inode_id;
        seed_metadata_fallback_records(&mut fs, inode_id);
        drop(fs);

        let mut fs2 = LocalFileSystem::open(&root).expect("reopen");
        evict_inode_for_metadata_fallback(&mut fs2, inode_id);
        assert!(!fs2.state.inodes.contains_key(&inode_id));
        let record = fs2.inode_record_only(inode_id).expect("inode_record_only");
        assert_eq!(record.inode_id, inode_id);
        drop(fs2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mounted_metadata_fallback_committed_inode_record_loads_after_reopen() {
        let (root, mut fs) = make_test_fs("mmfb_committed_reopen").expect("open");
        let record = fs.create_file("/testfile", 0o644).expect("create_file");
        let inode_id = record.inode_id;
        seed_metadata_fallback_records(&mut fs, inode_id);
        drop(fs);

        let mut fs2 = LocalFileSystem::open(&root).expect("reopen");
        evict_inode_for_metadata_fallback(&mut fs2, inode_id);
        assert!(!fs2.state.inodes.contains_key(&inode_id));
        let record = fs2
            .committed_inode_record(inode_id)
            .expect("committed_inode_record");
        assert_eq!(record.inode_id, inode_id);
        drop(fs2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mounted_metadata_fallback_ensure_inode_loaded_after_reopen() {
        let (root, mut fs) = make_test_fs("mmfb_ensure_reopen").expect("open");
        let record = fs.create_dir("/testdir", 0o755).expect("create_dir");
        let inode_id = record.inode_id;
        seed_metadata_fallback_records(&mut fs, inode_id);
        drop(fs);

        let mut fs2 = LocalFileSystem::open(&root).expect("reopen");
        evict_inode_for_metadata_fallback(&mut fs2, inode_id);
        assert!(!fs2.state.inodes.contains_key(&inode_id));
        assert!(!fs2.state.directories.contains_key(&inode_id));
        fs2.ensure_inode_loaded_for_write(inode_id)
            .expect("ensure_inode_loaded_for_write");
        assert!(fs2.state.inodes.contains_key(&inode_id));
        assert!(fs2.state.directories.contains_key(&inode_id));
        drop(fs2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mounted_metadata_fallback_inode_record_only_rejects_unknown_inode_id() {
        let (_root, fs) = make_test_fs("mmfb_unknown_id").expect("open");
        let bad_id = InodeId(999_999);
        let err = fs.inode_record_only(bad_id).unwrap_err();
        match err {
            FileSystemError::CorruptState { reason } => {
                assert!(
                    reason.contains("missing from the inode table"),
                    "expected inode-table error, got: {reason}"
                );
            }
            other => panic!("expected CorruptState, got {other:?}"),
        }
    }

    #[test]
    fn mounted_metadata_fallback_committed_inode_record_rejects_unknown_inode_id() {
        let (_root, fs) = make_test_fs("mmfb_committed_unknown").expect("open");
        let bad_id = InodeId(999_999);
        let err = fs.committed_inode_record(bad_id).unwrap_err();
        match err {
            FileSystemError::CorruptState { reason } => {
                assert!(reason.contains("missing from the inode table"));
            }
            other => panic!("expected CorruptState, got {other:?}"),
        }
    }

    fn evict_inode_for_metadata_fallback(fs: &mut LocalFileSystem, inode_id: InodeId) {
        Arc::make_mut(&mut fs.filesystem.state.inodes).remove(&inode_id);
        Arc::make_mut(&mut fs.filesystem.state.directories).remove(&inode_id);
        fs.inode_cache.borrow_mut().invalidate(inode_id);
    }

    fn seed_metadata_fallback_records(fs: &mut LocalFileSystem, inode_id: InodeId) {
        // Current committed recovery uses transaction-scoped metadata and
        // eagerly reconstructs in-memory state. Seed the standalone keys
        // explicitly so these invariant tests exercise only the fallback
        // read boundary.
        let inode = fs
            .state
            .inodes
            .get(&inode_id)
            .expect("fallback fixture inode exists")
            .clone();
        let inode_bytes = try_encode_inode(&inode).expect("encode fallback fixture inode");
        let directory_bytes = fs
            .state
            .directories
            .get(&inode_id)
            .map(|directory| encode_directory(&inode, directory));
        {
            let mut store = fs.store.pool_mut().primary_store_mut();
            let raw_store = store.raw_store_mut();
            raw_store
                .put(inode_object_key(inode_id), &inode_bytes)
                .expect("write fallback fixture inode");
            if let Some(bytes) = directory_bytes {
                raw_store
                    .put(directory_object_key(inode_id), &bytes)
                    .expect("write fallback fixture directory");
            }
        }
        fs.store
            .pool_mut()
            .sync_all()
            .expect("sync fallback fixture metadata");
    }

    #[test]
    fn mounted_metadata_fallback_preserves_missing_record_errors() {
        let (inode_root, mut inode_fs) =
            make_test_fs("mmfb_missing_inode").expect("open missing-inode fixture");
        let inode_id = inode_fs
            .create_file("/testfile", 0o644)
            .expect("create_file")
            .inode_id;
        inode_fs.do_commit().expect("commit inode fixture");
        seed_metadata_fallback_records(&mut inode_fs, inode_id);
        assert!(inode_fs
            .store
            .pool_mut()
            .primary_store_mut()
            .raw_store_mut()
            .delete(inode_object_key(inode_id))
            .expect("delete inode object"));
        evict_inode_for_metadata_fallback(&mut inode_fs, inode_id);
        assert!(matches!(
            inode_fs.inode_record_only(inode_id),
            Err(FileSystemError::CorruptState { reason })
                if reason == "known inode id references a missing inode object in store"
        ));
        drop(inode_fs);
        let _ = std::fs::remove_dir_all(&inode_root);

        let (directory_root, mut directory_fs) =
            make_test_fs("mmfb_missing_directory").expect("open missing-directory fixture");
        let directory_id = directory_fs
            .create_dir("/testdir", 0o755)
            .expect("create_dir")
            .inode_id;
        directory_fs.do_commit().expect("commit directory fixture");
        seed_metadata_fallback_records(&mut directory_fs, directory_id);
        assert!(directory_fs
            .store
            .pool_mut()
            .primary_store_mut()
            .raw_store_mut()
            .delete(directory_object_key(directory_id))
            .expect("delete directory object"));
        evict_inode_for_metadata_fallback(&mut directory_fs, directory_id);
        assert!(matches!(
            directory_fs.ensure_inode_loaded_for_write(directory_id),
            Err(FileSystemError::CorruptState { reason })
                if reason == "directory inode is missing its directory object in store"
        ));
        drop(directory_fs);
        let _ = std::fs::remove_dir_all(&directory_root);
    }

    #[test]
    fn mounted_metadata_fallback_preserves_corrupt_record_errors() {
        let (inode_root, mut inode_fs) =
            make_test_fs("mmfb_corrupt_inode").expect("open corrupt-inode fixture");
        let inode = inode_fs
            .create_file("/testfile", 0o644)
            .expect("create_file");
        let inode_id = inode.inode_id;
        inode_fs.do_commit().expect("commit inode fixture");
        seed_metadata_fallback_records(&mut inode_fs, inode_id);
        inode_fs
            .store
            .pool_mut()
            .primary_store_mut()
            .raw_store_mut()
            .put(inode_object_key(inode_id), b"not-an-inode")
            .expect("replace inode object with malformed bytes");
        evict_inode_for_metadata_fallback(&mut inode_fs, inode_id);
        assert!(matches!(
            inode_fs.committed_inode_record(inode_id),
            Err(FileSystemError::Decode {
                object: "local filesystem inode",
                ..
            })
        ));

        let mut mismatched_inode = inode;
        mismatched_inode.inode_id = InodeId::new(inode_id.get() + 1);
        inode_fs
            .store
            .pool_mut()
            .primary_store_mut()
            .raw_store_mut()
            .put(
                inode_object_key(inode_id),
                &try_encode_inode(&mismatched_inode).expect("encode mismatched inode"),
            )
            .expect("replace inode object with mismatched id");
        assert!(matches!(
            inode_fs.inode_record_only(inode_id),
            Err(FileSystemError::CorruptState { reason })
                if reason == "inode object id does not match requested id"
        ));
        drop(inode_fs);
        let _ = std::fs::remove_dir_all(&inode_root);

        let (directory_root, mut directory_fs) =
            make_test_fs("mmfb_corrupt_directory").expect("open corrupt-directory fixture");
        let directory_id = directory_fs
            .create_dir("/testdir", 0o755)
            .expect("create_dir")
            .inode_id;
        directory_fs.do_commit().expect("commit directory fixture");
        seed_metadata_fallback_records(&mut directory_fs, directory_id);
        directory_fs
            .store
            .pool_mut()
            .primary_store_mut()
            .raw_store_mut()
            .put(directory_object_key(directory_id), b"not-a-directory")
            .expect("replace directory object with malformed bytes");
        evict_inode_for_metadata_fallback(&mut directory_fs, directory_id);
        assert!(matches!(
            directory_fs.ensure_inode_loaded_for_write(directory_id),
            Err(FileSystemError::Decode {
                object: "local filesystem directory",
                ..
            })
        ));
        drop(directory_fs);
        let _ = std::fs::remove_dir_all(&directory_root);
    }
}

// ── commit_group recovery integration tests ─────────────────────────
#[cfg(test)]
mod recovery_integration_tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;
    use tidefs_local_object_store::segment_file_name;

    fn test_options() -> StoreOptions {
        StoreOptions::test_fast()
    }

    fn integrity_test_options() -> StoreOptions {
        StoreOptions {
            verify_read_checksums: true,
            ..StoreOptions::test_fast()
        }
    }

    fn temp_root(label: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("tidefs-recovery-int-{label}-{unique}"))
    }

    fn cleanup(path: &std::path::Path) {
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn rewritten_clean_metadata_advances_manifest_reuse_cursors() {
        let root = temp_root("rewritten-clean-metadata-cursor");
        let mut fs = LocalFileSystem::open_with_options(&root, test_options()).expect("open fs");
        let source = fs
            .create_file("/source", DEFAULT_FILE_PERMISSIONS)
            .expect("create source file");
        let original_directory_transaction = fs.filesystem.state.last_dir_write_tx[&ROOT_INODE_ID];

        fs.set_auto_commit(false).expect("defer hard-link commit");
        fs.link_file("/source", "/linked")
            .expect("create deferred hard link");

        // Model a lost dirty-tracking transition. Persistence must still
        // detect the live-byte divergence, publish the current metadata, and
        // advance its reuse cursors to the keys in that successor manifest.
        fs.clear_metalogue_dirty_tracking()
            .expect("clear stale dirty tracking");
        fs.mark_inode_metadata_dirty(source.inode_id);
        fs.do_commit()
            .expect("publish checksum-divergent clean metadata");
        let rewritten_transaction = fs
            .selected_committed_root_summary()
            .expect("read rewritten committed root")
            .transaction_id;
        assert_ne!(rewritten_transaction, original_directory_transaction);
        assert_eq!(
            fs.filesystem.state.last_dir_write_tx[&ROOT_INODE_ID], rewritten_transaction,
            "directory reuse must follow the metadata key actually published"
        );
        assert_eq!(
            fs.filesystem.state.last_inode_write_tx[&ROOT_INODE_ID], rewritten_transaction,
            "inode reuse must follow the metadata key actually published"
        );

        fs.mark_inode_metadata_dirty(source.inode_id);
        fs.do_commit()
            .expect("reuse rewritten metadata in the next commit");
        drop(fs);

        let reopened = LocalFileSystem::open_with_options(&root, test_options())
            .expect("reopen rewritten committed state");
        assert_eq!(reopened.stat("/source").expect("stat source").nlink, 2);
        assert_eq!(reopened.stat("/linked").expect("stat link").nlink, 2);
        drop(reopened);
        cleanup(&root);
    }

    fn namespace_create_fixture(
        fs: &mut LocalFileSystem,
        name: &str,
    ) -> (NamespaceEntry, InodeRecord) {
        let path = format!("/{name}");
        let inode = fs
            .create_file(&path, DEFAULT_FILE_PERMISSIONS)
            .expect("create namespace intent fixture");
        let entry = fs
            .state
            .directories
            .get(&ROOT_INODE_ID)
            .and_then(|directory| directory.get(name.as_bytes()))
            .cloned()
            .expect("namespace intent fixture entry");
        (entry, inode)
    }

    fn metadata_setattr_fixture(fs: &mut LocalFileSystem, name: &str) -> InodeRecord {
        let path = format!("/{name}");
        let mut inode = fs
            .create_file(&path, DEFAULT_FILE_PERMISSIONS)
            .expect("create metadata setattr intent fixture");
        inode.uid = 1000;
        inode.gid = 1001;
        inode.size = 4096;
        inode.data_version = 7;
        inode.metadata_version = 8;
        inode.posix_time = crate::types::PosixTimeRecord::new(11, 22, 33, 44);
        inode.subtree_rev = 3;
        inode
    }

    fn segment_path(segments_dir: &Path, segment_id: u64) -> PathBuf {
        if segments_dir.is_file() || (segments_dir.exists() && !segments_dir.is_dir()) {
            segments_dir.to_path_buf()
        } else {
            segments_dir.join(segment_file_name(segment_id))
        }
    }

    fn object_record_path(store: &LocalObjectStore, loc: ObjectLocation) -> PathBuf {
        segment_path(store.segments_dir(), loc.segment_id)
    }

    fn corrupt_bytes(path: &Path, offset: u64, len: u64) {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .expect("open segment for corruption");
        file.seek(SeekFrom::Start(offset))
            .expect("seek to corrupt offset");
        let mut buf = vec![0_u8; len as usize];
        file.read_exact(&mut buf).expect("read bytes to corrupt");
        for byte in &mut buf {
            *byte ^= 0xFF;
        }
        file.seek(SeekFrom::Start(offset)).expect("seek back");
        file.write_all(&buf).expect("write corrupted bytes");
    }

    fn corrupt_root_slot_payload(store: &LocalObjectStore, slot: u64) {
        let key = crate::object_keys::root_slot_object_key(slot);
        let loc = store
            .version_locations_of(key)
            .into_iter()
            .next()
            .expect("root slot must have at least one version");
        let path = object_record_path(store, loc);
        corrupt_bytes(&path, loc.payload_offset, 1);
    }

    /// Fresh filesystem open runs CommitGroupRecovery internally without error.
    #[test]
    fn fresh_open_triggers_commit_group_recovery_without_error() {
        let root = temp_root("fresh-recovery");
        let fs = LocalFileSystem::open_with_options(&root, test_options())
            .expect("fresh open should succeed with internal recovery");
        // CommitGroupStateMachine should be initialized from the recovered commit_group.
        // The starting commit_group id should be at least FIRST (1).
        assert!(fs.commit_group.current_commit_group().0 >= 1);
        // Verify filesystem is functional after recovery-integrated open.
        drop(fs);
        cleanup(&root);
    }

    /// Open-empty-close-reopen cycle preserves generation continuity.
    #[test]
    fn reopen_after_clean_close_preserves_generation() {
        let root = temp_root("reopen-gen");
        let gen1 = {
            let fs = LocalFileSystem::open_with_options(&root, test_options()).expect("first open");
            let gen = fs.filesystem.state.generation;
            drop(fs);
            gen
        };
        let gen2 = {
            let fs = LocalFileSystem::open_with_options(&root, test_options()).expect("reopen");
            let gen = fs.filesystem.state.generation;
            drop(fs);
            gen
        };
        // After clean close, the generation should be preserved.
        assert_eq!(gen1, gen2, "generation should persist across clean reopen");
        cleanup(&root);
    }

    /// CommitGroupRecovery on a fresh store returns FIRST as next_commit_group_id.
    #[test]
    fn fresh_store_recovery_returns_first_commit_group() {
        use tidefs_local_object_store::LocalObjectStore;
        let tmp = TempDir::new().expect("tempdir");
        let store =
            LocalObjectStore::open_with_options(tmp.path(), test_options()).expect("open store");
        let result =
            CommitGroupRecovery::recover(&store).expect("recovery should succeed on fresh store");
        assert_eq!(
            result.next_commit_group_id.0, 1,
            "fresh store should start at commit_group 1"
        );
        assert!(result.replayed_commit_groups.is_empty());
        assert!(result.torn_commit_groups.is_empty());
        assert!(result.committed_keys.is_empty());
    }

    /// Recovery on an empty store via scan returns no commit_groups.
    #[test]
    fn empty_store_scan_finds_no_commit_groups() {
        use tidefs_local_object_store::LocalObjectStore;
        let tmp = TempDir::new().expect("tempdir");
        let store =
            LocalObjectStore::open_with_options(tmp.path(), test_options()).expect("open store");
        let result =
            CommitGroupRecovery::scan(&store, None).expect("scan should succeed on empty store");
        assert_eq!(result.highest_committed_commit_group.0, 0);
        assert_eq!(result.next_commit_group_id.0, 1);
        assert!(result.torn_commit_groups.is_empty());
    }

    #[test]
    fn mounted_metadata_intent_raw_state_authority_flushes_namespace_create() {
        let tmp = TempDir::new().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(tmp.path(), StoreOptions::durable())
            .expect("open filesystem");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let (entry, inode) = namespace_create_fixture(&mut fs, "raw-authority");
        assert!(fs.filesystem.intent_log.is_empty());

        {
            let authority = MountedMetadataIntentRawStateAuthority::raw_metadata_only(
                &mut fs.filesystem.intent_log,
                fs.store.pool_mut(),
            );
            assert_eq!(
                authority.transform_mode(),
                MountedMetadataIntentTransformMode::MetadataRawOnlyNoDeviceTransforms
            );
            assert_eq!(
                authority.transform_ordering_boundary(),
                MOUNTED_RECOVERY_TRANSFORM_ORDERING
            );
        }

        let reply = fs
            .namespace_create_intent(ROOT_INODE_ID, entry.clone(), &inode)
            .expect("append namespace create intent");
        assert_eq!(reply, IntentLogReplyState::IntentDurable);
        assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 0);
        let entries = fs.filesystem.intent_log.pending_entries();
        assert_eq!(entries.len(), 1);
        match &entries[0].entry_kind {
            IntentLogEntryKind::NamespaceCreateIntent(intent) => {
                assert_eq!(intent.parent_inode_id, ROOT_INODE_ID);
                assert_eq!(intent.entry, entry);
                assert_eq!(intent.inode, inode);
                assert!(!entries[0].entry_kind.references_data_inode(inode.inode_id));
            }
            other => panic!("unexpected raw metadata intent: {other:?}"),
        }
    }

    #[test]
    fn mounted_metadata_intent_raw_state_authority_preserves_namespace_create_pressure_refusal() {
        let tmp = TempDir::new().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(tmp.path(), StoreOptions::durable())
            .expect("open filesystem");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let (entry, inode) = namespace_create_fixture(&mut fs, "raw-pressure");
        fs.filesystem.intent_log = IntentLog::with_config(IntentLogConfig {
            pressure_depth_threshold: 0,
            ..IntentLogConfig::default()
        });

        let reply = fs
            .namespace_create_intent(ROOT_INODE_ID, entry, &inode)
            .expect("append pressure fallback");
        assert_eq!(reply, IntentLogReplyState::Refused);
        assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 0);
        assert!(matches!(
            fs.filesystem.intent_log.pending_entries(),
            [IntentLogEntry {
                entry_kind: IntentLogEntryKind::PressureFallback,
                ..
            }]
        ));
    }

    #[test]
    fn mounted_metadata_intent_raw_state_authority_flushes_metadata_setattr() {
        let tmp = TempDir::new().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(tmp.path(), StoreOptions::durable())
            .expect("open filesystem");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let updated = metadata_setattr_fixture(&mut fs, "raw-setattr");
        assert!(fs.filesystem.intent_log.is_empty());

        {
            let authority = MountedMetadataIntentRawStateAuthority::raw_metadata_only(
                &mut fs.filesystem.intent_log,
                fs.store.pool_mut(),
            );
            assert_eq!(
                authority.transform_mode(),
                MountedMetadataIntentTransformMode::MetadataRawOnlyNoDeviceTransforms
            );
            assert_eq!(
                authority.transform_ordering_boundary(),
                MOUNTED_RECOVERY_TRANSFORM_ORDERING
            );
        }

        let reply = fs
            .metadata_setattr_intent(&updated)
            .expect("append metadata setattr intent");
        assert_eq!(reply, IntentLogReplyState::IntentDurable);
        assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 0);
        let entries = fs.filesystem.intent_log.pending_entries();
        assert_eq!(entries.len(), 1);
        match &entries[0].entry_kind {
            IntentLogEntryKind::MetadataSetattrIntent(inode) => {
                assert_eq!(inode, &updated);
                assert!(!entries[0]
                    .entry_kind
                    .references_data_inode(updated.inode_id));
                assert!(!entries[0]
                    .entry_kind
                    .is_namespace_sync_for_dir(ROOT_INODE_ID));
            }
            other => panic!("unexpected raw metadata intent: {other:?}"),
        }
    }

    #[test]
    fn mounted_metadata_intent_raw_state_authority_preserves_setattr_pressure_refusal() {
        let tmp = TempDir::new().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(tmp.path(), StoreOptions::durable())
            .expect("open filesystem");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let updated = metadata_setattr_fixture(&mut fs, "raw-setattr-pressure");
        fs.filesystem.intent_log = IntentLog::with_config(IntentLogConfig {
            pressure_depth_threshold: 0,
            ..IntentLogConfig::default()
        });

        let reply = fs
            .metadata_setattr_intent(&updated)
            .expect("append pressure fallback");
        assert_eq!(reply, IntentLogReplyState::Refused);
        assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 0);
        assert!(matches!(
            fs.filesystem.intent_log.pending_entries(),
            [IntentLogEntry {
                entry_kind: IntentLogEntryKind::PressureFallback,
                ..
            }]
        ));
    }

    #[test]
    fn mounted_metadata_intent_raw_state_authority_groups_ordinary_vfs_intents() {
        let tmp = TempDir::new().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(tmp.path(), StoreOptions::durable())
            .expect("open filesystem");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        let (entry, inode) = namespace_create_fixture(&mut fs, "grouped-metadata");
        let updated = metadata_setattr_fixture(&mut fs, "grouped-setattr");
        fs.filesystem.intent_log = IntentLog::with_config(IntentLogConfig {
            max_batch_entries: 2,
            pressure_depth_threshold: 4,
            ..IntentLogConfig::default()
        });

        assert_eq!(
            fs.namespace_create_group_commit_intent(ROOT_INODE_ID, entry.clone(), &inode)
                .expect("append first grouped intent"),
            IntentLogReplyState::ReplyEligible,
        );
        assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 1);
        assert_eq!(
            fs.metadata_setattr_group_commit_intent(&updated)
                .expect("append second grouped intent"),
            IntentLogReplyState::IntentDurable,
        );
        assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 0);

        assert_eq!(
            fs.namespace_create_group_commit_intent(ROOT_INODE_ID, entry, &inode)
                .expect("append third grouped intent"),
            IntentLogReplyState::ReplyEligible,
        );
        assert_eq!(
            fs.metadata_setattr_group_commit_intent(&updated)
                .expect("append fourth grouped intent"),
            IntentLogReplyState::IntentDurable,
        );
        assert_eq!(
            fs.metadata_setattr_group_commit_intent(&updated)
                .expect("enforce grouped intent pressure"),
            IntentLogReplyState::Refused,
        );
        assert_eq!(fs.filesystem.intent_log.pending_flush_count(), 0);
    }

    #[test]
    fn mounted_deferred_mutation_limit_sets_intent_bounds() {
        let tmp = TempDir::new().expect("tempdir");
        let mut fs = LocalFileSystem::open_with_options(tmp.path(), StoreOptions::durable())
            .expect("open filesystem");

        fs.set_max_uncommitted_mutations(64 * 1024)
            .expect("set mounted deferred-mutation bound");

        assert_eq!(
            fs.filesystem.intent_log.pressure_depth_threshold(),
            64 * 1024,
            "intent pressure must not force a hidden commit below the owning mutation bound"
        );
        assert_eq!(
            fs.filesystem.intent_log.max_batch_entries(),
            64 * 1024,
            "intent auto-flush must not force a hidden storage sync below the owning mutation bound"
        );
    }

    // ── RecoveryPolicy integration tests ──────────────────────────────────

    /// Verify that open with RecoveryPolicy::ReadOnly skips intent-log
    /// replay but still loads committed root state.
    #[test]
    fn recovery_policy_read_only_loads_state_without_replay() {
        use RecoveryPolicy;
        let tmp = TempDir::new().expect("tempdir");
        let mut store =
            LocalObjectStore::open_with_options(tmp.path(), test_options()).expect("open store");

        // Write a minimal committed root so there is state to load.
        let state = crate::recovery::initial_state();
        let auth_key = crate::default_root_authentication_key().expect("auth key");
        crate::persistence::persist_state(&mut store, &state, auth_key).expect("persist");

        let result = crate::recovery::load_latest_committed_state(
            &mut store,
            auth_key,
            RecoveryPolicy::ReadOnly,
        );
        assert!(result.is_ok(), "ReadOnly should load state without error");
        let loaded = result.unwrap();
        assert!(loaded.is_some(), "should find committed state");
    }

    #[test]
    fn read_only_open_does_not_create_missing_development_storage() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("missing-read-only-store");

        let opened =
            LocalFileSystem::open_named_pool_with_allocator_policy_and_root_authentication_key(
                &root,
                "tidefs",
                PoolRedundancyPolicy::default(),
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: RootAuthenticationKey::demo_key(),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::ReadOnly,
                    block_devices: None,
                },
            );

        assert!(opened.is_err(), "missing storage must be refused");
        assert!(
            !root.exists(),
            "read-only open must not create metadata or a device image"
        );
    }

    #[test]
    fn read_only_open_refuses_missing_committed_root_without_changing_device_bytes() {
        let tmp = TempDir::new().expect("tempdir");
        let metadata_dir = tmp.path().join("metadata");
        let device_path = tmp.path().join("device.img");
        std::fs::create_dir_all(&metadata_dir).expect("create metadata dir");
        let device = std::fs::File::create(&device_path).expect("create device image");
        device.set_len(32 * 1024 * 1024).expect("size device image");
        drop(device);
        let devices = [device_path.clone()];

        drop(
            LocalFileSystem::block_device_pool(
                &metadata_dir,
                &devices,
                None,
                None,
                &test_options(),
            )
            .expect("initialize pool without a filesystem root"),
        );
        let open = |policy| {
            LocalFileSystem::open_with_block_devices_and_recovery_policy(
                &metadata_dir,
                &devices,
                "tidefs",
                PoolRedundancyPolicy::default(),
                test_options(),
                RootAuthenticationKey::demo_key(),
                policy,
            )
        };
        let image = || std::fs::read(&device_path).expect("read entire member");
        let before = image();
        let error = open(RecoveryPolicy::ReadOnly).err();
        // Compare after the attempted open (and drop), even for an unexpected result.
        assert!(
            image() == before,
            "rootless read-only open changed member bytes"
        );
        assert!(
            matches!(
                error,
                Some(FileSystemError::CorruptState {
                    reason: "read-only open requires an existing canonical filesystem root"
                })
            ),
            "unexpected open result: {error:?}"
        );

        let mut writer = open(RecoveryPolicy::default()).expect("provision root");
        writer.create_file("/marker", 0o644).unwrap();
        writer.write_file("/marker", 0, b"provisioned").unwrap();
        writer.fsync_file("/marker").unwrap();
        drop(writer);
        let provisioned = image();
        let reader = open(RecoveryPolicy::ReadOnly).expect("open provisioned root");
        assert_eq!(reader.read_file("/marker").unwrap(), b"provisioned");
        drop(reader);
        assert!(
            image() == provisioned,
            "read-only control changed member bytes"
        );
    }

    #[test]
    fn required_replay_error_fails_closed_when_intent_log_is_corrupt() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let auth_key = crate::default_root_authentication_key().expect("auth key");

        {
            let fs = LocalFileSystem::open_with_options(&root, integrity_test_options())
                .expect("open filesystem");
            drop(fs);
        }

        {
            let mut pool = LocalFileSystem::default_development_pool(
                &root,
                &integrity_test_options(),
                None,
                None,
            )
            .expect("open development pool");
            pool.raw_primary_store_mut()
                .put(crate::object_keys::intent_log_head_object_key(), b"corrupt")
                .expect("put corrupt intent log head");
            pool.raw_primary_store_mut().sync_all().expect("sync");
        }

        let opened = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &root,
            LocalFileSystemOpenConfig {
                options: integrity_test_options(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: auth_key,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        );
        assert!(matches!(
            opened,
            Err(FileSystemError::CorruptState { reason })
                if reason == "intent log head has wrong size"
        ));
    }

    #[test]
    fn required_recovery_error_fails_closed_when_root_slots_are_corrupt() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let auth_key = crate::default_root_authentication_key().expect("auth key");

        {
            let fs = LocalFileSystem::open_with_options(&root, integrity_test_options())
                .expect("open filesystem");
            drop(fs);
        }

        {
            let pool = LocalFileSystem::default_development_pool(
                &root,
                &integrity_test_options(),
                None,
                None,
            )
            .expect("open development pool");
            let store = pool.raw_primary_store();
            let mut corrupted = 0;
            for slot in 0..FILESYSTEM_ROOT_SLOT_COUNT {
                let key = crate::object_keys::root_slot_object_key(slot);
                if store.version_locations_of(key).is_empty() {
                    continue;
                }
                corrupt_root_slot_payload(store, slot);
                corrupted += 1;
            }
            assert!(corrupted > 0, "expected at least one populated root slot");
        }

        let opened = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
            &root,
            LocalFileSystemOpenConfig {
                options: integrity_test_options(),
                allocator_policy: LocalStorageAllocatorPolicy::default(),
                root_authentication_key: auth_key,
                encryption: None,
                compression: None,
                log_device_device_path: None,
                recovery_policy: RecoveryPolicy::default(),
                block_devices: None,
            },
        );

        assert!(matches!(
            opened,
            Err(FileSystemError::CorruptState { reason })
                if reason == "root slots exist but no Pool-authorized committed root could be selected"
        ));
    }

    /// Verify that RecoveryPolicy::ReplayOnly (default) allows intent-log
    /// replay.
    #[test]
    fn recovery_policy_replay_only_allows_replay() {
        let p = RecoveryPolicy::ReplayOnly;
        assert!(p.allows_replay());
        assert!(!p.allows_repair_writeback());
    }

    /// Verify that scrub_repair_pass is gated by RecoveryPolicy and
    /// returns an empty ledger when repair is not permitted.
    #[test]
    #[cfg(feature = "distributed-repair")]
    fn scrub_repair_pass_gated_by_policy() {
        let tmp = TempDir::new().expect("tempdir");
        let opts = StoreOptions::test_fast();
        let fs =
            crate::LocalFileSystem::open_with_options(tmp.path(), opts).expect("open filesystem");

        // Default policy is ReplayOnly — repair writeback not allowed.
        let ledger = fs.scrub_repair_pass().expect("scrub_repair_pass");
        assert_eq!(ledger.repair_count, 0);
        assert_eq!(ledger.repair_failure_count, 0);
    }

    /// Transaction rollback must restore all mutable side ledgers (#5980).
    ///
    /// Creates a file inside a transaction, writes data, then rolls back.
    /// The next created file (which may reuse the same inode id) must not
    /// see leaked write-buffer data from the rolled-back transaction.
    /// Quota, space accounting, capacity authority, and dirty-page tracking
    /// must also be restored to pre-transaction state.
    #[test]
    fn transaction_rollback_restores_all_side_ledgers() {
        let root = temp_root("txn-rollback");
        let mut fs =
            LocalFileSystem::open_with_options(&root, test_options()).expect("open filesystem");
        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");

        // Record pre-transaction capacity state.
        let used_before = fs.dataset_capacity.used_bytes();
        let quota_table_before = fs.filesystem.state.quota_table.clone();
        let space_accounting_before = fs.filesystem.state.space_accounting.clone();

        // Begin transaction, create a file, write data.
        fs.begin_transaction().expect("begin_transaction");
        let _record = fs.create_file("/leaked-write", 0o644).expect("create_file");
        fs.write_file("/leaked-write", 0, b"ZZZZZZZZ")
            .expect("write_file");

        // Rollback must discard all mutations.
        fs.rollback_transaction().expect("rollback_transaction");

        // The rolled-back file must not be visible.
        assert!(
            fs.lookup("/leaked-write").is_err(),
            "rolled-back file must not exist"
        );

        // Create a fresh file — may reuse the same inode id.
        let fresh = fs.create_file("/clean-file", 0o644).expect("create_file2");

        // Read the fresh file: must be empty (0 bytes), no leaked write buffer.
        let content = fs.read_file("/clean-file").expect("read_file");
        assert!(
            content.is_empty(),
            "fresh file must be empty, got {} bytes with prefix {:?}",
            content.len(),
            content.get(..8.min(content.len()))
        );

        // Verify write_buffers do not contain data for the fresh inode.
        assert!(
            fs.write_buffers
                .get(&fresh.inode_id)
                .map(|wb| wb.is_empty())
                .unwrap_or(true),
            "write buffer for fresh inode must be empty or absent"
        );

        // Capacity authority must be restored (no leaked allocation).
        let used_after = fs.dataset_capacity.used_bytes();
        assert_eq!(
            used_before, used_after,
            "capacity used_bytes must be restored after rollback: before={used_before} after={used_after}",
        );

        // Quota table must be restored.
        assert_eq!(
            quota_table_before, fs.filesystem.state.quota_table,
            "quota table must be restored after rollback"
        );

        // Space accounting must be restored.
        assert_eq!(
            space_accounting_before, fs.filesystem.state.space_accounting,
            "space accounting must be restored after rollback"
        );

        drop(fs);
        cleanup(&root);
    }

    #[test]
    fn transaction_rollback_restores_rewrite_trim_side_ledgers() {
        let root = temp_root("txn-rollback-rewrite-trims");
        let mut fs =
            LocalFileSystem::open_with_options(&root, test_options()).expect("open filesystem");

        let created = fs.create_file("/rewrite-me", 0o644).expect("create_file");
        let old_content = b"stable old content".to_vec();
        let committed = fs
            .replace_content(created.inode_id, created, old_content.clone())
            .expect("write old content");
        fs.tick_background_services()
            .expect("tick background services");

        let reclaim_depth_before = fs.reclaim_queue_depth();
        let deferred_trims_before = fs.deferred_rewrite_trims.len();

        fs.set_auto_commit(false)
            .expect("test setup mutation must be admitted");
        fs.begin_transaction().expect("begin_transaction");
        fs.replace_content(
            committed.inode_id,
            committed.clone(),
            b"rolled back content".to_vec(),
        )
        .expect("rewrite inside transaction");

        assert!(
            fs.reclaim_queue_depth() > reclaim_depth_before
                || fs.deferred_rewrite_trims.len() > deferred_trims_before,
            "transactional rewrite must stage trim side state before rollback"
        );

        fs.rollback_transaction().expect("rollback_transaction");

        assert_eq!(
            fs.reclaim_queue_depth(),
            reclaim_depth_before,
            "rollback must restore reclaim queue trim state"
        );
        assert_eq!(
            fs.deferred_rewrite_trims.len(),
            deferred_trims_before,
            "rollback must restore deferred rewrite trim state"
        );
        assert_eq!(
            fs.read_file("/rewrite-me").expect("read after rollback"),
            old_content,
            "rollback must leave the pre-transaction content reachable"
        );

        drop(fs);
        cleanup(&root);
    }

    #[test]
    fn recovery_policy_read_only_open_preserves_uncommitted_intents() {
        use crate::tests::{seed_durable_write_before_replay, INTENT_REPLAY_CRASH_PAYLOAD};
        let root = TempDir::new().unwrap();
        seed_durable_write_before_replay(root.path());
        let image = LocalFileSystem::default_development_device_path(root.path());
        let devices = std::slice::from_ref(&image);
        let observe = || {
            let pool = LocalFileSystem::block_device_pool_with_recovery_policy(
                root.path(),
                devices,
                "tidefs",
                PoolRedundancyPolicy::default(),
                None,
                None,
                &test_options(),
                RecoveryPolicy::ReadOnly,
            )
            .expect("open independent read-only observer");
            let raw = pool.raw_primary_store();
            let keyspace = FilesystemObjectKeyspace::new(tidefs_pool_runtime::ROOT_DATASET_ID);
            let log = IntentLog::load_for_dataset(raw, keyspace.dataset_id()).unwrap();
            let [entry] = log.pending_entries() else {
                panic!("expected one persisted write intent")
            };
            let IntentLogEntryKind::SyncWriteRange {
                inode_id,
                offset,
                length,
                payload_digest,
                ..
            } = &entry.entry_kind
            else {
                panic!("expected a sync write")
            };
            assert_eq!(
                (*offset, *length, *payload_digest),
                (
                    0,
                    INTENT_REPLAY_CRASH_PAYLOAD.len() as u64,
                    tidefs_local_object_store::checksum64(INTENT_REPLAY_CRASH_PAYLOAD)
                )
            );
            let read = |key| raw.get(key).unwrap().expect("missing intent object");
            let payload = read(keyspace.intent_log_data(entry.entry_id));
            assert_eq!(payload, INTENT_REPLAY_CRASH_PAYLOAD);
            (
                *inode_id,
                entry.root_anchor.clone(),
                read(keyspace.intent_log_head()),
                read(keyspace.intent_log_entry(entry.entry_id)),
                payload,
            )
        };
        let before = observe();
        {
            let mut reader = LocalFileSystem::open_with_block_devices_and_recovery_policy(
                root.path(),
                devices,
                "tidefs",
                PoolRedundancyPolicy::default(),
                test_options(),
                default_root_authentication_key().unwrap(),
                RecoveryPolicy::ReadOnly,
            )
            .expect("open the provisioned filesystem without replay");
            assert_eq!(reader.lookup("/f").unwrap(), before.0);
            assert_eq!(
                IntentLogRootAnchor::from_committed_root_summary(
                    &reader.selected_committed_root_summary().unwrap()
                ),
                before.1
            );
            assert_eq!(reader.read_file("/f").unwrap(), b"committed baseline");
            assert_eq!(
                observe(),
                before,
                "opening and reading must preserve the exact intent"
            );
        }
        assert_eq!(
            observe(),
            before,
            "closing must not retire or replace the intent"
        );
    }
    // -- TXG durability fence barrier tests ---------------------------------

    /// Verify that register_dirty + notify_committed wakes an fsync waiter.
    #[test]
    fn txg_fsync_barrier_wakes_on_commit() {
        let gate = SyncGate::new();
        gate.register_dirty(42, CommitGroupId(1));

        let sync = CommitGroupSync::new(gate.clone());

        let handle = std::thread::spawn(move || {
            sync.fsync(42).unwrap();
        });

        std::thread::sleep(std::time::Duration::from_millis(50));
        gate.notify_committed(CommitGroupId(1));

        handle.join().unwrap();
    }

    /// Verify that syncfs barrier wakes on notify_synced.
    #[test]
    fn txg_syncfs_barrier_wakes_on_notify_synced() {
        let gate = SyncGate::new();
        let sync = CommitGroupSync::new(gate.clone());

        let handle = std::thread::spawn(move || {
            sync.syncfs().unwrap();
        });

        std::thread::sleep(std::time::Duration::from_millis(50));
        gate.notify_synced();

        handle.join().unwrap();
    }

    /// Verify that durable_commit_group advances correctly.
    #[test]
    fn txg_durable_commit_group_advances_on_commit() {
        let gate = SyncGate::new();
        assert_eq!(gate.durable_commit_group(), CommitGroupId(0));

        gate.notify_committed(CommitGroupId(1));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(1));

        gate.notify_committed(CommitGroupId(3));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(3));

        // Does not regress.
        gate.notify_committed(CommitGroupId(2));
        assert_eq!(gate.durable_commit_group(), CommitGroupId(3));
    }

    /// Verify register_dirty with no matching notify leaves waiter blocked.
    #[test]
    fn txg_fsync_barrier_blocks_without_notify() {
        let gate = SyncGate::new();
        gate.register_dirty(99, CommitGroupId(1));

        let sync = CommitGroupSync::new(gate.clone());

        let handle = std::thread::spawn(move || {
            sync.fsync(99).unwrap();
        });

        // After 100ms the thread should still be waiting.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!handle.is_finished());

        // Now notify: the barrier should wake.
        gate.notify_committed(CommitGroupId(1));
        handle.join().unwrap();
    }

    /// Verify fsync on an unregistered inode returns immediately.
    #[test]
    fn txg_fsync_barrier_noop_for_unregistered_inode() {
        let gate = SyncGate::new();
        let sync = CommitGroupSync::new(gate);
        // Should return Ok immediately -- no dirty data registered.
        sync.fsync(404).unwrap();
    }

    /// Verify that fsync on a real LocalFileSystem advances the durable
    /// commit group and that fsync_wait_barrier returns immediately after.
    #[test]
    fn txg_fsync_advances_durable_commit_group_in_live_fs() {
        use tempfile::TempDir;
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("pool");

        // Session 1: create a filesystem, write data, fsync.
        let durable_after_fsync = {
            let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
                &root,
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: default_root_authentication_key().expect("auth key"),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: None,
                },
            )
            .expect("open fs");

            // Before any write, durable commit group should be 0.
            // (A fresh filesystem starts with generation 1 but no commit yet.)
            let before = fs.durable_commit_group();

            fs.create_file("/barrier.txt", DEFAULT_FILE_PERMISSIONS)
                .expect("create file");
            fs.write_file("/barrier.txt", 0, b"txg barrier data")
                .expect("write");
            fs.fsync_file("/barrier.txt").expect("fsync");

            let after = fs.durable_commit_group();
            assert!(
                after > before,
                "durable_commit_group must advance after fsync: before={before}, after={after}"
            );

            // fsync_wait_barrier should return immediately since the data
            // is already committed (register_dirty + notify_committed happened).
            fs.fsync_wait_barrier(2) // inode 2: root=1, barrier.txt=2
                .expect("fsync_wait_barrier on already-committed inode");

            // Verify barrier counters advanced.
            let snap = fs.fsync_stats_snapshot();
            assert!(
                snap.fsync_barrier_wait_count > 0,
                "fsync_barrier_wait_count must be >0 after fsync_wait_barrier call"
            );

            after
        };

        // Session 2: reopen and verify data survived.
        {
            let fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
                &root,
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: default_root_authentication_key().expect("auth key"),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: None,
                },
            )
            .expect("reopen fs");

            let data = fs.read_file("/barrier.txt").expect("read file");
            assert_eq!(
                data, b"txg barrier data",
                "data must survive fsync + reopen"
            );

            // Recovery must never regress behind the fsync boundary.  Clean
            // close is allowed to publish a later root while draining other
            // mounted state, so exact equality is not the durability rule.
            let after_reopen = fs.durable_commit_group();
            assert!(
                after_reopen >= durable_after_fsync,
                "durable_commit_group regressed across reopen: {after_reopen} < {durable_after_fsync}"
            );
            fs.fsync_wait_barrier(2)
                .expect("recovered sync gate covers the durable file boundary");
        }

        // Cleanup
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn named_dataset_create_and_open_uses_independent_typed_root() {
        use tempfile::TempDir;

        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("pool");
        let dataset_id = DatasetId::from_bytes([0x45; 16]);
        let root_content_identity;

        {
            let mut fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
                &root,
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: default_root_authentication_key().expect("auth key"),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: None,
                },
            )
            .expect("open root filesystem");
            fs.create_dir("/root-only", DEFAULT_DIRECTORY_PERMISSIONS)
                .expect("create root-only directory");
            fs.create_file("/same.bin", DEFAULT_FILE_PERMISSIONS)
                .expect("create root file");
            fs.write_file("/same.bin", 0, b"root-dataset-bytes")
                .expect("write root file");
            fs.fsync_file("/same.bin").expect("fsync root file");
            let record = fs.stat("/same.bin").expect("stat root file");
            root_content_identity = (record.inode_id, record.data_version);
            fs.create_snapshot("shared")
                .expect("create root filesystem snapshot");
            fs.create_filesystem_dataset(
                "named",
                dataset_id,
                Vec::new(),
                DatasetFlags::default_create(),
                SyncGuarantee::Local,
            )
            .expect("publish named filesystem root");
        }

        {
            let mut fs = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
                &root,
                "tidefs",
                PoolRedundancyPolicy::default(),
                "named",
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: default_root_authentication_key().expect("auth key"),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: None,
                },
            )
            .expect("open named filesystem root");
            assert_eq!(fs.mounted_dataset_id(), *dataset_id.as_bytes());
            assert!(
                fs.destroy_filesystem_dataset("named").is_err(),
                "a mounted filesystem must not destroy its own canonical root"
            );
            assert!(fs.stat("/root-only").is_err());
            fs.create_dir("/named-only", DEFAULT_DIRECTORY_PERMISSIONS)
                .expect("create named-only directory");
            fs.create_file("/same.bin", DEFAULT_FILE_PERMISSIONS)
                .expect("create named file");
            fs.write_file("/same.bin", 0, b"named-dataset-data")
                .expect("write named file");
            let record = fs.stat("/same.bin").expect("stat named file");
            fs.fdatasync_inode(record.inode_id, true)
                .expect("fdatasync named file through its dataset keyspace");
            assert_eq!(
                (record.inode_id, record.data_version),
                root_content_identity,
                "equal logical content identities must remain dataset-isolated"
            );
            fs.create_snapshot("shared")
                .expect("create named filesystem snapshot");

            let root_snapshot_id = fs
                .dataset_catalog()
                .snapshot_lookup("root@shared")
                .expect("root snapshot remains in the shared catalog");
            let named_snapshot_id = fs
                .dataset_catalog()
                .snapshot_lookup("named@shared")
                .expect("named snapshot has a dataset-qualified catalog path");
            assert_ne!(
                root_snapshot_id, named_snapshot_id,
                "same-named snapshots of different filesystems require distinct identities"
            );
            assert_eq!(
                fs.dataset_catalog()
                    .lineage_parent("root@shared")
                    .expect("read root snapshot lineage"),
                Some(tidefs_pool_runtime::ROOT_DATASET_ID)
            );
            assert_eq!(
                fs.dataset_catalog()
                    .lineage_parent("named@shared")
                    .expect("read named snapshot lineage"),
                Some(dataset_id)
            );
        }

        {
            let fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
                &root,
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: default_root_authentication_key().expect("auth key"),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: None,
                },
            )
            .expect("reopen root filesystem");
            fs.stat("/root-only").expect("root directory survived");
            assert!(fs.stat("/named-only").is_err());
            assert_eq!(
                fs.read_file("/same.bin").expect("read root file"),
                b"root-dataset-bytes"
            );
        }

        {
            let mut fs = LocalFileSystem::open_named_pool_filesystem_dataset_with_allocator_policy_and_root_authentication_key(
                &root,
                "tidefs",
                PoolRedundancyPolicy::default(),
                "named",
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: default_root_authentication_key().expect("auth key"),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: None,
                },
            )
            .expect("reopen named filesystem");
            fs.stat("/named-only").expect("named directory survived");
            assert!(fs.stat("/root-only").is_err());
            assert_eq!(
                fs.read_file("/same.bin").expect("read named file"),
                b"named-dataset-data"
            );
            assert_eq!(
                fs.list_snapshots_checked()
                    .expect("validate named snapshot authority")
                    .len(),
                1
            );
            let selected = fs
                .selected_current_root_summary()
                .expect("read named canonical root summary");
            let probe = fs
                .recovery_probe_report()
                .expect("probe named canonical root");
            assert_eq!(probe.selected_transaction_id, Some(selected.transaction_id));
            assert_eq!(probe.selected_generation, Some(selected.generation));
            assert_eq!(
                probe.selected_inode_count,
                Some(fs.filesystem.state.inodes.len() as u64)
            );
            let audit = fs.recovery_audit().expect("audit named canonical root");
            assert_eq!(audit.selected_root, Some(selected.clone()));
            assert_eq!(audit.valid_committed_roots, vec![selected.clone()]);
            let verifier = fs
                .online_verifier_report()
                .expect("verify named canonical root");
            assert_eq!(verifier.outcome, OnlineVerifierOutcome::Clean);
            assert_eq!(verifier.selected_root, Some(selected));
            assert_eq!(verifier.verified_snapshot_roots, 1);

            let corruption_detected = Arc::new(AtomicBool::new(false));
            let mut scrubber = BackgroundScrubber::new(
                fs.store.pool().config().clone(),
                fs.store.pool().properties().clone(),
                StoreOptions::test_fast(),
                RootAuthenticationKey::demo_key(),
                dataset_id,
                Duration::ZERO,
                Arc::clone(&corruption_detected),
            );
            let background_scrub = scrubber
                .tick(&ServiceBudget::DEFAULT_TICK)
                .expect("run named filesystem background scrub");
            assert!(
                background_scrub.processed > 0,
                "named background scrub must inspect committed content"
            );
            assert_eq!(
                background_scrub.errors, 0,
                "named background scrub report: {background_scrub:?}"
            );
            assert!(!corruption_detected.load(Ordering::SeqCst));

            // Exercise deferred receipt promotion with logical keys, then
            // prove that the mounted dataset keyspace is applied exactly once
            // when the physical reclaim entry is queued.
            let replacement_bytes = b"named deferred replacement";
            let mut replacement_record = fs.stat("/same.bin").expect("stat named file");
            replacement_record.inode_id = InodeId::new(9_001);
            replacement_record.data_version = 2;
            replacement_record.metadata_version = 2;
            replacement_record.size = replacement_bytes.len() as u64;
            let old_logical_key = content_object_key_for_version(replacement_record.inode_id, 1);
            let new_logical_key = content_object_key_for_version(replacement_record.inode_id, 2);
            let keyspace = fs.object_keyspace();
            fs.store
                .pool_mut()
                .put_with_receipt(
                    DeviceIoClass::Data,
                    keyspace.scope(new_logical_key),
                    &encode_content(&replacement_record, replacement_bytes),
                )
                .expect("publish named replacement receipt");
            fs.deferred_rewrite_trims
                .push((old_logical_key, new_logical_key));
            fs.process_deferred_rewrite_trims()
                .expect("promote named deferred reclaim");
            assert!(fs.deferred_rewrite_trims.is_empty());
            let expected_reclaim_key =
                ReclaimObjectKey(*keyspace.scope(old_logical_key).as_bytes());
            assert!(
                fs.reclaim_queue
                    .lock()
                    .unwrap()
                    .entries()
                    .iter()
                    .any(|(key, _entry)| *key == expected_reclaim_key),
                "deferred reclaim must queue the dataset-scoped physical key"
            );

            let record = fs.stat("/same.bin").expect("stat named file");
            let content_key = fs
                .object_keyspace()
                .content(record.inode_id, record.data_version);
            let scrub = fs
                .scrub_mounted_content_for_test()
                .expect("scrub named filesystem content");
            assert!(scrub.is_clean(), "named scrub report: {scrub:?}");
            let retention = fs
                .safe_root_retention_plan()
                .expect("plan multi-filesystem retention");
            assert!(retention.protected_object_keys.contains(&content_key));
            fs.safe_reclaim_unprotected_objects()
                .expect("compact while retaining every canonical filesystem graph");
            assert_eq!(
                fs.list_snapshots_checked()
                    .expect("named snapshot graph survives compaction")
                    .len(),
                1
            );
            fs.dataset_catalog()
                .snapshot_lookup("root@shared")
                .expect("root snapshot graph survives named compaction");
            fs.dataset_catalog()
                .snapshot_lookup("named@shared")
                .expect("named snapshot graph survives named compaction");
            assert_eq!(
                fs.read_file("/same.bin")
                    .expect("read named file after compaction"),
                b"named-dataset-data"
            );
        }

        {
            let fs = LocalFileSystem::open_with_allocator_policy_and_root_authentication_key(
                &root,
                LocalFileSystemOpenConfig {
                    options: test_options(),
                    allocator_policy: LocalStorageAllocatorPolicy::default(),
                    root_authentication_key: default_root_authentication_key().expect("auth key"),
                    encryption: None,
                    compression: None,
                    log_device_device_path: None,
                    recovery_policy: RecoveryPolicy::default(),
                    block_devices: None,
                },
            )
            .expect("reopen root filesystem after named compaction");
            assert_eq!(
                fs.read_file("/same.bin")
                    .expect("read root file after named compaction"),
                b"root-dataset-bytes"
            );
            assert_eq!(
                fs.list_snapshots_checked()
                    .expect("root snapshot graph survives named compaction")
                    .len(),
                1
            );
        }
    }
}
