// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![forbid(unsafe_code)]

//! Canonical Pool-backed ownership above raw object/device I/O.
//!
//! `PoolRuntime` binds the dataset catalog, pool properties, and exact typed
//! semantic roots in one checksum-protected publication. Dataset engines write
//! immutable semantic objects first and publish the canonical root last, so a
//! reopen selects either the previous complete composition or its complete
//! successor.

pub mod filesystem_reclaim_index;
pub mod read_view;
mod pending_payload;
#[cfg(target_os = "linux")]
mod publication;
#[cfg(target_os = "linux")]
pub use publication::FilesystemCut;
#[cfg(target_os = "linux")]
use publication::{Publisher, RootContract, RootDependency, RootFlight, RootIssue, RootOffer};
#[cfg(target_os = "linux")]
mod hosted_refill;
#[cfg(target_os = "linux")]
pub use hosted_refill::{HostedRefill, HostedRepack, RepackSource, RepackObservation};
#[cfg(target_os = "linux")]
mod hosted_repair;
#[cfg(target_os = "linux")]
pub use hosted_repair::HostedRepair;
pub use pending_payload::{
    DirtyWindow, ImportDependencies, PayloadClaim, PayloadCut, PayloadSeal, StagedFileCheckpoint,
    MAX_DIRTY_BYTES,
};
#[cfg(target_os = "linux")]
pub use pending_payload::{
    DrainEdit, FileAdmission, FileBatch, FileDrain, FileDrainHandoff, FileEdit,
    FilePartition, FileVersion,
};
use pending_payload::PendingPayload;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tidefs_dataset_catalog::{
    CatalogError, DatasetCatalog, DatasetFlags, DatasetId, DatasetType, SyncGuarantee,
};
use tidefs_dataset_properties::{
    resolve_access_readonly_for_mount_authority, PropertyDefinitionV1, PropertySet, PropertyValue,
};
use tidefs_local_object_store::pool::{
    CanonicalImage, CheckpointBudget,
    CanonicalRootReplacement, Pool, PoolConfig, PoolProperties, PoolRedundancyPolicy,
    IngestStartupRootIdentity,
    MemberMapWalk, MirrorMapWalk, ObservedMemberNode, ObservedMirrorMapNode, ObservedTwoPaths, PreparedMemberMapPair,
    PreparedMemberNodeWalk, PreparedMemberReads, PreparedMirrorMapPair, PreparedMirrorPayloadRead,
    RawCanonicalBirth, RawCanonicalSelection, RawReceiptIdentity,
    ReplacementCommitAdmission, ReplacementReread,
};
pub use tidefs_local_object_store::pool::{IngestDependencyIdentity, ReplacementCommitCredit, ReplacementReadCredit};
pub use ingest_startup::{IngestFrozenClosure, IngestGraphRead, IngestStreamExtent, IngestStreamTarget};
use tidefs_local_object_store::{
    DeviceBacking, DeviceClass, DeviceConfig, DeviceIoClass, DeviceKind, DeviceMediaClass,
    ObjectKey, PlacementReceipt, RawRepack, StoreError, StoreOptions,
};

mod ingest_startup;
mod ingest_reclaim;
pub use ingest_reclaim::{inspect_exported_ingest_reclaim, IngestReclaimReceipt, IngestReclaimSpan, IngestRetirement, VerifiedIngestReclaim};
mod replicated_volume;
mod volume_ranges;
#[cfg(target_os = "linux")]
mod volume_host;
#[cfg(target_os = "linux")]
pub use volume_host::{HostedVolumeData, VolumeReadOwner};
#[cfg(target_os = "linux")]
mod volume_install;
#[cfg(target_os = "linux")]
pub use volume_install::{HostVolumeTurn, PendingVolumeInstall, VolumeCollectStep};
mod volume_read_turn;
pub use volume_read_turn::{MountedFileTurn, MountedReadWake, MountedVolumeRead};
#[cfg(target_os = "linux")]
mod volume_packs;
mod volume_retirement;
mod volume_scrub;
pub use volume_scrub::{VolumeCloneCheck, VolumeRollbackCheck, VolumeScrub, VolumeScrubReport};
pub use replicated_volume::{CommittedVolumeWrite, PublishedVolumeWrite};

use blake3;
mod pool_root_wire;
mod selected_rows;
use selected_rows::DatasetRows;
use pool_root_wire::{POOL_ROOT_MAGIC, POOL_ROOT_VERSION, POOL_ROOT_VERSION_RECLAIM};
mod volume_keys_wire;
mod volume_root_wire;
mod volume_map_wire;
use volume_root_wire::PAYLOAD_LEN as VOLUME_ROOT_PAYLOAD_LEN;
mod snapshot_root_wire;
const CHECKSUM_LEN: usize = 32;
const DEFAULT_VOLUME_BLOCK_SIZE: u32 = volume_root_wire::BLOCK;
const VOLUME_CHUNK_SIZE: usize = volume_root_wire::CHUNK;
const VOLUME_RECLAIM_PLAN_MAGIC: &[u8; 8] = b"TFSVRCL1";
const VOLUME_RECLAIM_PLAN_VERSION: u16 = 1;
const VOLUME_RECLAIM_HANDOFF_LIMIT: usize = 1024;
const MAX_VOLUME_RECLAIM_PLAN_KEYS: usize = 1_000_000;
const MAX_PENDING_VOLUME_RECLAIM_PLANS: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BlockDeviceOpenMode {
    Writable,
    ReadOnly,
}

/// Stable root-filesystem identity shared by all product compositions.
pub const ROOT_DATASET_ID: DatasetId = DatasetId::from_bytes([0_u8; 16]);

/// Apply the durable per-filesystem key domain used by the Pool and the filesystem.
pub fn filesystem_object_key(id: DatasetId, key: ObjectKey) -> ObjectKey {
    key.scoped_filesystem(*id.as_bytes())
}

/// Errors from the shared Pool runtime.
#[derive(Debug)]
pub enum PoolRuntimeError {
    Store(StoreError),
    Catalog(CatalogError),
    CorruptRoot(&'static str),
    MissingRoot(DatasetId),
    WrongRootType {
        dataset_id: DatasetId,
        expected: DatasetRootKind,
        actual: DatasetRootKind,
    },
    InvalidFilesystem(&'static str),
    InvalidVolume(&'static str),
    InvalidSnapshot(&'static str),
    DatasetRenameIdentityChanged { entry: &'static str },
    UnsupportedDatasetProperties(&'static str),
    StaleVolumeHandle(DatasetId),
    InvalidPayloadClaim,
    FileSuccessorDeferred,
    DirtyWindowFull,
    VolumeAlreadyExported(DatasetId),
    VolumeExportActive {
        dataset_id: DatasetId,
        operation: &'static str,
    },
    PublicationOutcomeUncertain(StoreError),
    PublicationRequiresReopen,
    ExternalMutationAuthorityExpired {
        operation: &'static str,
    },
    PhysicalNoSpace {
        requested_bytes: u64,
        available_bytes: u64,
    },
    InvalidCapacityGeometry {
        total_bytes: u64,
        used_bytes: u64,
        available_bytes: u64,
    },
    Bounds,
    Io {
        operation: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for PoolRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "Pool storage error: {error}"),
            Self::Catalog(error) => write!(f, "dataset catalog error: {error}"),
            Self::CorruptRoot(reason) => write!(f, "canonical Pool root is corrupt: {reason}"),
            Self::MissingRoot(id) => write!(f, "dataset {id} has no published semantic root"),
            Self::WrongRootType {
                dataset_id,
                expected,
                actual,
            } => write!(
                f,
                "dataset {dataset_id} root type is {actual:?}, expected {expected:?}"
            ),
            Self::InvalidFilesystem(reason) => write!(f, "invalid filesystem: {reason}"),
            Self::InvalidVolume(reason) => write!(f, "invalid volume: {reason}"),
            Self::InvalidSnapshot(reason) => write!(f, "invalid snapshot: {reason}"),
            Self::DatasetRenameIdentityChanged { entry } => {
                write!(f, "rename {entry} identity changed during writable recovery")
            }
            Self::UnsupportedDatasetProperties(reason) => {
                write!(f, "unsupported dataset properties: {reason}")
            }
            Self::InvalidPayloadClaim => write!(f, "payload reservation belongs to another Pool owner"),
            Self::FileSuccessorDeferred => write!(f, "file write needs an open Pool publication turn"),
            Self::StaleVolumeHandle(id) => {
                write!(f, "volume {id} was changed through another open handle")
            }
            Self::DirtyWindowFull => f.write_str("Pool dirty data needs writeback"),
            Self::VolumeAlreadyExported(id) => {
                write!(f, "volume {id} is already actively exported")
            }
            Self::VolumeExportActive {
                dataset_id,
                operation,
            } => write!(
                f,
                "volume {dataset_id} is actively exported; close it before {operation}"
            ),
            Self::PublicationOutcomeUncertain(error) => write!(
                f,
                "canonical Pool publication outcome is uncertain; reopen before mutation: {error}"
            ),
            Self::PublicationRequiresReopen => f.write_str(
                "canonical Pool publication outcome is uncertain; reopen before mutation",
            ),
            Self::ExternalMutationAuthorityExpired { operation } => write!(
                f,
                "external mutation authority expired before {operation}; reopen with current authority"
            ),
            Self::PhysicalNoSpace {
                requested_bytes,
                available_bytes,
            } => write!(
                f,
                "Pool has {available_bytes} physical bytes available for a {requested_bytes}-byte allocation"
            ),
            Self::InvalidCapacityGeometry {
                total_bytes,
                used_bytes,
                available_bytes,
            } => write!(
                f,
                "Pool capacity geometry is invalid: total={total_bytes}, used={used_bytes}, available={available_bytes}"
            ),
            Self::Bounds => f.write_str("volume I/O is outside committed capacity"),
            Self::Io {
                operation,
                path,
                source,
            } => write!(f, "{operation} {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for PoolRuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) | Self::PublicationOutcomeUncertain(error) => Some(error),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<StoreError> for PoolRuntimeError {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}

impl From<CatalogError> for PoolRuntimeError {
    fn from(value: CatalogError) -> Self {
        match value {
            CatalogError::UnsupportedProperties(reason) => Self::UnsupportedDatasetProperties(reason),
            other => Self::Catalog(other),
        }
    }
}

pub type Result<T> = std::result::Result<T, PoolRuntimeError>;

/// Original create fields checked before either engine prepares metadata.
/// This checks the input only, not the selected parent or name vacancy.
pub struct DatasetCreateProperties(Vec<u8>);

impl DatasetCreateProperties {
    pub fn check(properties: Vec<u8>) -> Result<Self> {
        PropertySet::check_unbound_placement(&properties)
            .map_err(PoolRuntimeError::UnsupportedDatasetProperties)?;
        Ok(Self(properties))
    }
}

/// Caller-neutral live physical capacity of the opened Pool.
///
/// Used bytes and object count describe storage, not reservations. Available
/// bytes exclude append headroom already promised to unpublished datasets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolPhysicalCapacity {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub object_count: u64,
}

/// One runtime-local exclusive export registry.
///
/// Durable Pool state never contains this registry. An export exists only
/// while a real carrier in this process holds its RAII pin.
#[derive(Debug, Default)]
struct ActiveVolumeExports {
    paths: Mutex<BTreeMap<DatasetId, String>>,
    // Scheduling only. No bytes or authority cross this atomic.
    writeback_generation: AtomicU64,
    repeat: Mutex<volume_read_turn::Slot>,
    repeat_waiter: std::sync::atomic::AtomicU8,
    repeat_changed: std::sync::Condvar,
}

impl ActiveVolumeExports {
    fn pin(self: &Arc<Self>, dataset_id: DatasetId, path: &str, read_only: bool) -> Result<VolumeExportPin> {
        let mut active = self
            .paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let std::collections::btree_map::Entry::Vacant(entry) = active.entry(dataset_id) else {
            return Err(PoolRuntimeError::VolumeAlreadyExported(dataset_id));
        };
        entry.insert(path.to_owned());
        Ok(VolumeExportPin {
            owner: Arc::clone(self),
            dataset_id,
            read_only,
            observed_writeback: self.writeback_generation.load(Ordering::Relaxed),
        })
    }

    fn contains(&self, dataset_id: DatasetId) -> bool {
        self.paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&dataset_id)
    }

    fn under(&self, ancestor: &str) -> Option<DatasetId> {
        self.paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find_map(|(&id, path)| {
                (path == ancestor
                    || path.strip_prefix(ancestor).is_some_and(|s| s.starts_with(['/', '@'])))
                    .then_some(id)
            })
    }
}

#[derive(Debug)]
struct VolumeExportPin {
    owner: Arc<ActiveVolumeExports>,
    dataset_id: DatasetId,
    read_only: bool,
    observed_writeback: u64,
}

impl Drop for VolumeExportPin {
    fn drop(&mut self) {
        self.owner.discard_repeat(self.dataset_id);
        self.owner
            .paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.dataset_id);
    }
}

#[derive(Debug, Default)]
struct VolumeReadPins {
    next_id: u64,
    roots: BTreeMap<u64, DatasetRootRef>,
}

/// A volume handle keeps its exact committed view, even after the catalog
/// selects a different root. The read pin is independent of export exclusion.
struct VolumeReadPin {
    owner: Arc<Mutex<VolumeReadPins>>,
    id: u64,
}

impl VolumeReadPin {
    fn new(owner: &Arc<Mutex<VolumeReadPins>>, root: DatasetRootRef) -> Result<Self> {
        let mut pins = owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = pins.next_id;
        pins.next_id = id.checked_add(1).ok_or(PoolRuntimeError::Bounds)?;
        pins.roots.insert(id, root);
        Ok(Self {
            owner: Arc::clone(owner),
            id,
        })
    }

    fn advance(&mut self, root: DatasetRootRef) {
        let mut pins = self
            .owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pins
            .roots
            .get_mut(&self.id)
            .expect("an open handle owns its pin") = root;
    }
}

impl Drop for VolumeReadPin {
    fn drop(&mut self) {
        self.owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .roots
            .remove(&self.id);
    }
}

/// Process-local monotonic deadline shared with an external writer authority.
///
/// The authority source supplies the remaining validity after authenticating
/// its grant. Sharing this gate with each dataset engine prevents time spent
/// validating or transferring that grant from restarting the lease window.
#[derive(Clone, Debug)]
pub struct ExternalMutationDeadline {
    state: Arc<ExternalMutationDeadlineState>,
}

#[derive(Debug)]
struct ExternalMutationDeadlineState {
    origin: Instant,
    deadline_elapsed_ms: AtomicU64,
}

impl ExternalMutationDeadline {
    /// Construct from one process-local absolute deadline without restarting
    /// the caller's already-elapsing validity window.
    #[must_use]
    pub fn new_until(valid_until: Instant) -> Self {
        let origin = Instant::now();
        let remaining_ms = u64::try_from(
            valid_until
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        Self {
            state: Arc::new(ExternalMutationDeadlineState {
                origin,
                deadline_elapsed_ms: AtomicU64::new(remaining_ms),
            }),
        }
    }

    /// Advance to one process-local absolute deadline without extending it by
    /// time spent validating or transferring the renewed grant. Returns false
    /// instead of reviving a deadline that is already expired or fenced.
    pub fn renew_until(&self, valid_until: Instant) -> bool {
        let elapsed_ms = u64::try_from(self.state.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
        let remaining_ms = u64::try_from(
            valid_until
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        if remaining_ms == 0 {
            return false;
        }
        let deadline = elapsed_ms.saturating_add(remaining_ms).max(1);
        let mut current = self.state.deadline_elapsed_ms.load(Ordering::Acquire);
        loop {
            let observed_elapsed_ms =
                u64::try_from(self.state.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
            if current == 0 || current <= observed_elapsed_ms {
                return false;
            }
            match self.state.deadline_elapsed_ms.compare_exchange_weak(
                current,
                deadline,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }

    /// Expire the shared authority immediately.
    pub fn fence(&self) {
        self.state.deadline_elapsed_ms.store(0, Ordering::Release);
    }

    #[must_use]
    pub fn is_live(&self) -> bool {
        !self.remaining().is_zero()
    }

    /// Conservative process-local validity still available to a caller.
    #[must_use]
    pub fn remaining(&self) -> Duration {
        let deadline_ms = self.state.deadline_elapsed_ms.load(Ordering::Acquire);
        Duration::from_millis(deadline_ms).saturating_sub(self.state.origin.elapsed())
    }

    /// Exact process-local deadline represented by this gate.
    #[must_use]
    pub fn valid_until(&self) -> Option<Instant> {
        let deadline_ms = self.state.deadline_elapsed_ms.load(Ordering::Acquire);
        if deadline_ms == 0 {
            None
        } else {
            self.state
                .origin
                .checked_add(Duration::from_millis(deadline_ms))
        }
    }
}

/// Semantic engine selected by a typed dataset-root reference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum DatasetRootKind {
    Filesystem = 1,
    Volume = 2,
    Snapshot = 3,
}

impl DatasetRootKind {
    fn decode(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Filesystem),
            2 => Ok(Self::Volume),
            3 => Ok(Self::Snapshot),
            _ => Err(PoolRuntimeError::CorruptRoot("unknown dataset-root kind")),
        }
    }

    fn from_dataset_type(value: DatasetType) -> Self {
        match value {
            DatasetType::Filesystem => Self::Filesystem,
            DatasetType::Volume => Self::Volume,
            DatasetType::Snapshot => Self::Snapshot,
        }
    }
}

/// Exact immutable semantic object selected by the canonical Pool root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DatasetRootRef {
    pub dataset_id: DatasetId,
    pub kind: DatasetRootKind,
    pub object_key: ObjectKey,
    pub digest: [u8; 32],
    pub semantic_generation: u64,
}

/// A serial filesystem replacement's exact predecessor. It grants no write
/// or allocation authority and cannot be carried across Pool reopen.
pub struct FilesystemRootReplacement {
    owner: Arc<PendingPayload>,
    attempt: Arc<()>,
    generation: u64,
    placement_epoch: u64,
    source: DatasetRootRef,
    selection: RawCanonicalSelection,
}

/// A durable but unselected typed root, bound to its capture and staged batch.
/// The filesystem still has to verify its signed contents before publication.
pub struct StagedFilesystemReplacement {
    attempt: Arc<()>,
    reference: DatasetRootRef,
    receipt: PlacementReceipt,
    predecessor: PlacementReceipt,
    records: Vec<(ObjectKey, RawReceiptIdentity)>,
}

impl StagedFilesystemReplacement {
    pub fn reference(&self) -> DatasetRootRef {
        self.reference
    }
}

/// Serial replacement decision from the owner that checked the capture.
/// Only `StaleCapture` identifies a stale same-owner attempt before the
/// final-read debit. Errors never authorize a retry; an uncertain write
/// keeps the owner's reopen fence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum FilesystemReplacementOutcome {
    WrongOwnerOrAttempt,
    StaleCapture,
    EvidenceChanged,
    ReceiptGenerationNotReserved,
    FinalReadNotFunded,
    FinalReadRejected,
    CommitNotFunded,
    CommitNotAdmitted,
    PredecessorChangedAfterFinalRead,
    PredecessorNotAdmittedAfterFinalRead,
    Selected,
}

/// One immutable semantic root to install with a staged metadata transition.
#[derive(Clone, Copy, Debug)]
pub struct DatasetRootUpdate<'a> {
    pub dataset_id: DatasetId,
    pub kind: DatasetRootKind,
    pub semantic_generation: u64,
    pub bytes: &'a [u8],
    /// Unwritten logical bytes selected with this filesystem transaction.
    /// Snapshots and volumes do not grant writable file reservations.
    pub unwritten_bytes: u64,
}

/// The filesystem supplies an immutable queue index and the new pages it names.
/// The Pool publishes the index with the same selector as the semantic roots.
#[derive(Clone, Copy)]
pub struct FilesystemReclaimQueueUpdate<'a> {
    pub dataset_id: DatasetId,
    pub index: &'a [u8],
    pub pages: &'a [(ObjectKey, Vec<u8>)],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ImmutableObjectRef {
    object_key: ObjectKey,
    digest: [u8; 32],
}

/// Share only immutable catalog inputs. No root table, selection or
/// mutable catalog inherits a previous validation decision.
#[derive(Clone, Debug)]
struct RootCatalog {
    value: Arc<DatasetCatalog>,
    join: Arc<std::sync::OnceLock<CatalogRootJoin>>,
    wire: Arc<std::sync::OnceLock<Vec<u8>>>,
}

impl RootCatalog {
    fn new(value: DatasetCatalog) -> Self {
        Self { value: Arc::new(value), join: Arc::default(), wire: Arc::default() }
    }

    fn edit(&mut self) -> &mut DatasetCatalog {
        // Detach before handing out a mutable borrow, even if an edit
        // subsequently fails or changes properties but not identities.
        if let Some(join) = Arc::get_mut(&mut self.join) { join.take(); } else { self.join = Arc::default(); }
        if let Some(wire) = Arc::get_mut(&mut self.wire) { wire.take(); } else { self.wire = Arc::default(); }
        Arc::make_mut(&mut self.value)
    }

    fn checked(&self) -> Result<&CatalogRootJoin> {
        if self.join.get().is_none() {
            let join = CatalogRootJoin::new(&self.value)?;
            // Concurrent readers can only derive the same immutable rows.
            let _ = self.join.set(join);
        }
        Ok(self.join.get().expect("checked catalog image"))
    }

    fn encoded(&self) -> &[u8] {
        self.wire.get_or_init(|| self.value.encode())
    }
}

impl std::ops::Deref for RootCatalog {
    type Target = DatasetCatalog;
    fn deref(&self) -> &DatasetCatalog { &self.value }
}

#[derive(Debug)]
struct RootProperties {
    value: PropertySet,
    wire: Vec<u8>,
}

impl RootProperties {
    fn new(value: PropertySet) -> Arc<Self> {
        let wire = value.to_key_value_blob();
        Arc::new(Self { value, wire })
    }
}

/// A logical selection identity. This does not claim that any snapshot
/// was actually loaded. A filesystem may compare it only against its own
/// exact, already checked membership version, never as read evidence.
#[derive(Debug)]
pub struct SnapshotBindings {
    owner: std::sync::Weak<pending_payload::PendingPayload>,
    source: DatasetId,
    changed_at: u64,
    placement: u64,
}

impl SnapshotBindings {
    pub fn same_selection(&self, runtime: &PoolRuntime, source: DatasetId) -> bool {
        self.source == source && self.changed_at == runtime.snapshot_bindings_changed_at
            && std::ptr::eq(self.owner.as_ptr(), Arc::as_ptr(&runtime.pending_payload))
            && self.placement == runtime.pool.placement_epoch() && runtime.has_selected_filesystem(source)
    }
}

impl PoolRuntime {
    fn bound_singleton(&self) -> Option<RawCanonicalSelection> {
        self.pool.bind_raw_canonical(self.raw_canonical_birth?)
    }

    fn has_selected_filesystem(&self, source: DatasetId) -> bool {
        self.selected_canonical_digest.is_some() && self.pending_metadata.is_none()
            && self.ensure_publishable().is_ok() && self.bound_singleton().is_some()
            && self.dataset_root(source).is_some_and(|row| row.kind == DatasetRootKind::Filesystem)
    }

    pub fn selected_snapshot_bindings(&self, source: DatasetId) -> Option<SnapshotBindings> {
        self.has_selected_filesystem(source).then(|| SnapshotBindings {
            owner: Arc::downgrade(&self.pending_payload), source,
            changed_at: self.snapshot_bindings_changed_at, placement: self.pool.placement_epoch(),
        })
    }

    /// Check the complete selected inventory of one source, not a staged
    /// catalog or a subset of the retaining names. This is a cold check.
    pub fn selected_snapshot_inventory_matches(&self, source: DatasetId, names: &BTreeSet<DatasetId>) -> Result<bool> {
        if !self.has_selected_filesystem(source) { return Ok(false); }
        let mut count = 0;
        for (path, id, kind, _, _, _) in self.root.catalog.list_all() {
            if kind == DatasetType::Snapshot && self.root.catalog.lineage_parent(&path)? == Some(source) {
                if !names.contains(&id) { return Ok(false); }
                count += 1;
            }
        }
        Ok(count == names.len())
    }
}

/// One checksum-protected pool composition.
#[derive(Clone, Debug)]
struct CanonicalPoolRoot {
    generation: u64,
    // Set by the selecting encoder and consumed at settlement. A selected
    // root never lends this transient evidence to the next candidate.
    encoded_selection: Option<(u64, usize, [u8; 32])>,
    checked_predecessor: Option<CheckedPredecessor>,
    catalog: RootCatalog,
    pool_properties: Arc<RootProperties>,
    dataset_roots: selected_rows::RootRows,
    filesystem_reclaim_indexes: DatasetRows<[u8; 32]>,
    file_reservations: FileReservations,
    volume_reclaim_cursors: Arc<Vec<VolumeReclaimCursor>>,
    pack_directory: Option<PathBuf>,
    replicated_volume: Option<replicated_volume::Binding>,
    member_next_records: BTreeMap<[u8; 16], u64>,
}

/// Identity of the checked logical predecessor, not a physical append
/// reservation. A clean route change can reprice against it without
/// rebasing the candidate or repeating the catalog join.
#[derive(Clone, Debug)]
struct CheckedPredecessor {
    owner: std::sync::Weak<PendingPayload>,
    generation: u64,
    digest: Option<[u8; 32]>,
}

impl CanonicalPoolRoot {
    fn encode_for_selection(&mut self) -> CanonicalImage {
        let image = CanonicalImage::finish(encode_pool_body(self));
        self.encoded_selection = Some((self.generation, image.len(), image.digest()));
        image
    }

    /// Only the number of member rows affects the quote. The final
    /// encoder must still take the actual frontier from the Pool.
    fn encoded_len(&self) -> usize {
        self.encoded_len_with_frontiers(self.member_next_records.len())
    }

    fn encoded_len_with_frontiers(&self, members: usize) -> usize {
        let header = POOL_ROOT_MAGIC.len() + 2 + 8 + 5 * 4 + 1
            + 4 * usize::from(!self.filesystem_reclaim_indexes.is_empty());
        header + self.catalog.encoded().len() + self.pool_properties.wire.len()
            + self.dataset_roots.len() * pool_root_wire::Dataset::LEN
            + self.volume_reclaim_cursors.len() * (32 + 32 + 8 + 8)
            + usize::from(self.replicated_volume.is_some()) * pool_root_wire::BINDING_BYTES
            + members * (16 + 8)
            + self.filesystem_reclaim_indexes.len() * (16 + 32)
            + self.pack_directory.as_ref().map_or(0, |path| path.as_os_str().as_encoded_bytes().len())
            + CHECKSUM_LEN
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VolumeReclaimCursor {
    plan: ImmutableObjectRef,
    candidate_count: u64,
    next_index: u64,
}

#[derive(Clone, Debug)]
struct PoolMetadataCandidate {
    catalog: DatasetCatalog,
}

// A volume can advance its root many times without changing a single file
// reservation. Clone the index by reference; resize only the changed entry.
#[derive(Clone, Debug, Default)]
struct FileReservations {
    bytes: DatasetRows<u64>,
    total: u64,
}

impl FileReservations {
    fn set(&mut self, id: DatasetId, bytes: u64) -> Result<()> {
        let old = self.bytes.get(&id).copied().unwrap_or(0);
        if old != bytes {
            let remaining = self.total.checked_sub(old).ok_or(
                PoolRuntimeError::CorruptRoot("filesystem reservation total is below the selected amount"),
            )?;
            let total = remaining.checked_add(bytes).ok_or(
                PoolRuntimeError::CorruptRoot("filesystem reservation total overflow"),
            )?;
            self.bytes.stage_reservation(id, bytes);
            self.total = total;
        }
        Ok(())
    }
}

/// A read-only view of the catalog selected by the Pool's durability barrier.
/// Readers do not lock the Pool; writers never hold this lock across I/O.
#[derive(Clone, Debug)]
pub struct CommittedDatasetCatalog(Arc<RwLock<Arc<DatasetCatalog>>>);

impl CommittedDatasetCatalog {
    pub fn snapshot(&self) -> Option<Arc<DatasetCatalog>> {
        self.0.read().ok().map(|catalog| Arc::clone(&catalog))
    }
}

/// Neutral owner shared by filesystem and volume dataset engines.
/// One turn per imported standalone owner. The Pool mutex serializes
/// closing admission with media selection, but is never held while parked.
#[derive(Default, Debug)]
pub struct StandaloneCheckpointAdmission {
    closed: std::sync::atomic::AtomicBool,
    event: Mutex<u64>,
    changed: std::sync::Condvar,
}

impl StandaloneCheckpointAdmission {
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// The caller holds the Pool owner and has found a retryable append refusal.
    pub fn reserve(&self) -> Option<StandaloneCheckpointTurn<'_>> {
        (!self.closed.swap(true, Ordering::AcqRel)).then(|| StandaloneCheckpointTurn(self))
    }

    fn signal(&self) {
        let mut event = self.event.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *event = event.wrapping_add(1);
        self.changed.notify_all();
    }

    /// Called only after a detached plan has consumed or dropped its pin.
    pub fn read_stage_finished(&self) {
        if self.closed() {
            self.signal();
        }
    }

    pub fn wait_open_until(&self, deadline: Instant) -> bool {
        let event = self.event.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let left = deadline.saturating_duration_since(Instant::now());
        drop(self.changed.wait_timeout_while(event, left, |_| self.closed())
            .unwrap_or_else(std::sync::PoisonError::into_inner));
        !self.closed() && Instant::now() < deadline
    }

    pub fn wait_open(&self) {
        let event = self.event.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(self.changed.wait_while(event, |_| self.closed())
            .unwrap_or_else(std::sync::PoisonError::into_inner));
    }
}

pub struct StandaloneCheckpointTurn<'a>(&'a StandaloneCheckpointAdmission);

impl StandaloneCheckpointTurn<'_> {
    // Observe before checking the live pin count. A completion between
    // checking the count and going to sleep cannot lose its notification.
    pub fn event(&self) -> u64 {
        *self.0.event.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn wait(&self, seen: u64, remaining: std::time::Duration) {
        let event = self.0.event.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(self.0.changed.wait_timeout_while(event, remaining, |current| *current == seen)
            .unwrap_or_else(std::sync::PoisonError::into_inner));
    }
}

impl Drop for StandaloneCheckpointTurn<'_> {
    fn drop(&mut self) {
        self.0.closed.store(false, Ordering::Release);
        self.0.signal();
    }
}

#[derive(Debug)]
pub struct PoolRuntime {
    committed_catalog: CommittedDatasetCatalog,
    pool: Pool,
    root: CanonicalPoolRoot,
    pending_metadata: Option<PoolMetadataCandidate>,
    #[cfg(feature = "root-sync-fault")]
    next_root_sync_failure: Option<std::io::Error>,
    external_mutation_deadline: Option<ExternalMutationDeadline>,
    last_volume_reclaim: VolumeReclaimOutcome,
    active_volume_exports: Arc<ActiveVolumeExports>,
    volume_read_pins: Arc<Mutex<VolumeReadPins>>,
    pending_payload: Arc<PendingPayload>,
    #[cfg(target_os = "linux")]
    publisher: Publisher,
    canonical_root_len: u64,
    // Last selecting generation to replace the catalog or a snapshot
    // row. Import identity prevents generation reuse after reopen.
    snapshot_bindings_changed_at: u64,
    selected_canonical_digest: Option<[u8; 32]>,
    raw_canonical_birth: Option<RawCanonicalBirth>,
    ingest_startup_root: Option<IngestStartupRootIdentity>,
    named_volume_retirement_pending: bool,
    standalone_turn: Arc<StandaloneCheckpointAdmission>,
}

/// The selected predecessor observed before one mounted file commit.
#[derive(Debug)]
pub struct LocalFileSyncStart {
    generation: u64,
    birth: Option<RawCanonicalBirth>,
    source: Option<DatasetRootRef>,
}

/// A semantic candidate borrows the caller's signed immutable objects.
/// Neither a member frontier nor an append quote survives a route change.
struct RootClosure<'a> {
    next: CanonicalPoolRoot,
    entries: Vec<(ObjectKey, &'a [u8])>,
}

/// Only a funded but unsupported shared shape can use the coupled
/// publisher. A clean capacity refusal cannot spend combined credit.
enum SharedIssue { Unfunded, Declined, Selected }

struct FileObligations {
    len: usize,
    protected: u64,
    preview: u64,
}

/// The mounted writer names the required guarded contract *before* issue.
/// A prior-file turn is never allowed to use any of these fallback routes.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub enum FilesystemFallback {
    Ordinary,
    Coupled,
}

#[cfg(target_os = "linux")]
#[must_use]
pub enum FilesystemIssue {
    /// No eligible combined plan. The caller still owns every dependency.
    NotApplicable,
    Selected,
    Posted(PostedFilesystemCheckpoint),
}

/// The caller retains the host checkpoint turn and the mounted writer's
/// exclusion until this job joins. No Pool reference escapes the post.
#[cfg(target_os = "linux")]
#[must_use = "collect the original hosted checkpoint or reopen the Pool"]
pub struct PostedFilesystemCheckpoint {
    flight: RootFlight,
    source: DatasetRootRef,
    successor: DatasetRootRef,
    queue: Option<[u8; 32]>,
    post_only: bool,
    host: tidefs_local_object_store::host_io::HostIo,
}

/// Borrow the original checkpoint through the mounted owner's table service.
/// The service may advance the reclaim index but not the dataset root.
#[cfg(target_os = "linux")]
#[must_use = "complete the file barrier before acknowledging this cut"]
pub struct PostedFilesystemSync<'a> {
    job: &'a mut PostedFilesystemCheckpoint,
    selected: DatasetRootRef,
    queue: Option<[u8; 32]>,
    generation: u64,
}

#[cfg(target_os = "linux")]
impl PostedFilesystemCheckpoint {
    pub fn readiness(&self) -> std::os::fd::BorrowedFd<'_> {
        self.flight.pending.readiness()
    }
}

impl PoolRuntime {
    /// Open the canonical composition carried by `pool`, or an unpublished
    /// empty composition for a genuinely fresh Pool.
    pub fn open(pool: Pool) -> Result<Self> {
        let (root_bytes, pending_selection, ingest_startup_root) = if pool.is_ingest_startup_inspection() {
            let (bytes, identity) = pool.read_ingest_startup_root()?;
            (Some(bytes), None, Some(identity))
        } else {
            let (bytes, pending) = pool.read_canonical_root_for_open()?;
            (bytes, pending, None)
        };
        // Use the exact bytes admitted by the cold receipt read, not a
        // serialization of the decoded composition. An ingest inspection
        // envelope is not the ordinary canonical payload.
        let selected_canonical_digest = if ingest_startup_root.is_none()
            && !(pool.is_read_only() && pending_selection.is_some())
        {
            root_bytes.as_deref().map(|bytes| *blake3::hash(bytes).as_bytes())
        } else {
            None
        };
        let root =
            match root_bytes {
                Some(bytes) => match ingest_startup_root {
                    Some(identity) => ingest_startup::decode_selected(&pool, identity, &bytes)?,
                    None => decode_pool_root(&bytes)?,
                },
                None => CanonicalPoolRoot {
                    generation: 0,
                    encoded_selection: None,
                    checked_predecessor: None,
                    catalog: RootCatalog::new(DatasetCatalog::new()),
                    pool_properties: RootProperties::new(PropertySet::new()),
                    dataset_roots: selected_rows::RootRows::default(),
                    file_reservations: FileReservations::default(),
                    filesystem_reclaim_indexes: BTreeMap::new().into(),
                    volume_reclaim_cursors: Arc::default(),
                    pack_directory: None,
                    replicated_volume: None,
                    member_next_records: BTreeMap::new(),
                },
            };
        if pool.is_offline_rebake() && (pending_selection.is_some() || root.generation == 0
            || root.pack_directory.is_some() || root.replicated_volume.is_some()
            || !root.volume_reclaim_cursors.is_empty())
        {
            return Err(PoolRuntimeError::InvalidFilesystem("offline rebake requires a settled local composition"));
        }
        if ingest_startup_root.is_some() && (root.generation == 0 || root.pack_directory.is_some()
            || root.replicated_volume.is_some())
        {
            return Err(PoolRuntimeError::InvalidFilesystem("ingest startup requires a settled local composition"));
        }
        if pool.is_degraded_ec_export() && (root.generation == 0
            || root.pack_directory.is_some() || root.replicated_volume.is_some()
            || root.dataset_roots.values().any(|reference| reference.kind == DatasetRootKind::Volume))
        {
            return Err(PoolRuntimeError::InvalidFilesystem("degraded erasure export requires a filesystem composition without volumes or packs"));
        }
        // The independent decoder already checked both indexes. An
        // unpublished empty composition has no decoder to discharge it.
        if root.generation == 0 { root.validate_bindings(None)?; }
        pool.verify_raw_member_next_records(&root.member_next_records)?;
        replicated_volume::verify_head(&pool, &root)?;
        #[cfg(target_os = "linux")]
        let pool = {
            let mut pool = pool;
            if let Some(directory) = &root.pack_directory {
                pool.open_named_pack_directory(directory)?;
            }
            pool
        };
        #[cfg(not(target_os = "linux"))]
        if root.pack_directory.is_some() {
            return Err(PoolRuntimeError::InvalidVolume("selected pack directory requires Linux"));
        }
        for reference in root.dataset_roots.values() {
            let bytes = load_immutable_object(&pool, reference)?;
            if reference.kind == DatasetRootKind::Volume {
                decode_volume_root(&bytes)?;
            }
        }
        let canonical_root_len = root.encoded_len() as u64;
        let root_price = pool.data_object_append_cost(canonical_root_len)?;
        // A crash can lose the owner's discard hint after a successful
        // sync. Try the same authenticated retirement on the recovered
        // history if a bounded window can still strand named payloads.
        let may_resume_named_retirement = !pool.is_read_only() && !pool.is_offline_rebake()
            && ingest_startup_root.is_none()
            && root.replicated_volume.is_none()
            && root.dataset_roots.values().any(|reference| reference.kind == DatasetRootKind::Volume);
        let has_file_grants = root.file_reservations.total != 0;
        let resume_after_open = may_resume_named_retirement && !has_file_grants && pool.has_fragmented_raw_idle_window();
        let mut runtime = Self {
            committed_catalog: CommittedDatasetCatalog(Arc::new(RwLock::new(root.catalog.value.clone()))),
            canonical_root_len,
            selected_canonical_digest: None,
            snapshot_bindings_changed_at: 0,
            raw_canonical_birth: if ingest_startup_root.is_none() { pool.raw_canonical_birth() } else { None },
            ingest_startup_root,
            pool,
            root,
            pending_metadata: None,
            #[cfg(feature = "root-sync-fault")]
            next_root_sync_failure: None,
            external_mutation_deadline: None,
            last_volume_reclaim: VolumeReclaimOutcome::default(),
            active_volume_exports: Arc::new(ActiveVolumeExports::default()),
            volume_read_pins: Arc::default(),
            pending_payload: Arc::new(PendingPayload::new(root_price)),
            #[cfg(target_os = "linux")]
            publisher: Publisher::Idle,
            named_volume_retirement_pending: resume_after_open,
            standalone_turn: Arc::default(),
        };
        runtime.apply_parity_worker_policy();
        runtime.root.catalog.validate_published_lineage()?;
        runtime.validate_snapshot_roots()?;
        runtime.validate_volume_clones()?;
        #[cfg(target_os = "linux")]
        runtime.verify_selected_named_pack_custody()?;
        if let Some(pending) = pending_selection {
            runtime.pool.finish_canonical_root_open(pending)?;
        }
        runtime.selected_canonical_digest = selected_canonical_digest;
        if !runtime.pool.is_read_only() && !runtime.pool.is_offline_rebake() {
            runtime.last_volume_reclaim =
                runtime.resume_volume_reclaim(VOLUME_RECLAIM_HANDOFF_LIMIT, volume_retirement::ReleaseScope::WritableReopen);
            if may_resume_named_retirement && has_file_grants
                && (runtime.volume_claim_checkpoint_eligible() || runtime.pool.has_complete_raw_protection_mirror())
                && !runtime.root.volume_reclaim_cursors.iter().any(|cursor| cursor.next_index < cursor.candidate_count)
            {
                volume_retirement::retire_named_on_writable_reopen(&mut runtime)?;
            }
        }
        Ok(runtime)
    }

    /// Identity of the typed root verified by this closed startup owner.
    /// This is a startup observation, not an authorization to write.
    pub fn ingest_startup_root_identity(&self) -> Option<IngestStartupRootIdentity> {
        self.ingest_startup_root
    }

    /// Inspect the installed pair's assigned graph on the very same closed
    /// member. Consumes the closed Pool so no later inspection can replenish
    /// its read credit. An unused landing yields no graph input.
    pub fn inspect_ingest_graph<T, E: From<PoolRuntimeError>>(
        pool: Pool, inspect: impl FnOnce(IngestGraphRead<'_>) -> std::result::Result<T, E>,
    ) -> std::result::Result<Option<T>, E> {
        let (bytes, identity) = pool.read_ingest_startup_root().map_err(PoolRuntimeError::from)?;
        let (root, read) = ingest_startup::decode(&pool, identity, &bytes, true)?;
        root.catalog.checked()?.validate_roots(root.dataset_roots.iter())?;
        pool.verify_raw_member_next_records(&root.member_next_records).map_err(PoolRuntimeError::from)?;
        read.map(inspect).transpose()
    }

    /// Open a labelled Pool directly from operator-selected devices without
    /// constructing a filesystem engine.
    pub fn open_block_devices(
        metadata_dir: &Path,
        block_devices: &[PathBuf],
        pool_name: &str,
        redundancy_policy: PoolRedundancyPolicy,
        options: &StoreOptions,
    ) -> Result<Self> {
        Self::open_device_paths(
            metadata_dir,
            block_devices,
            pool_name,
            redundancy_policy,
            options,
            BlockDeviceOpenMode::Writable,
        )
    }

    /// Inspect an existing labelled Pool without opening any writable members.
    pub fn open_block_devices_read_only(
        metadata_dir: &Path,
        block_devices: &[PathBuf],
        pool_name: &str,
        redundancy_policy: PoolRedundancyPolicy,
        options: &StoreOptions,
    ) -> Result<Self> {
        Self::open_device_paths(
            metadata_dir,
            block_devices,
            pool_name,
            redundancy_policy,
            options,
            BlockDeviceOpenMode::ReadOnly,
        )
    }

    fn open_device_paths(
        metadata_dir: &Path,
        block_devices: &[PathBuf],
        pool_name: &str,
        redundancy_policy: PoolRedundancyPolicy,
        options: &StoreOptions,
        mode: BlockDeviceOpenMode,
    ) -> Result<Self> {
        let mut devices = Vec::with_capacity(block_devices.len());
        for path in block_devices {
            let backing =
                match tidefs_pool_scan::classify_pool_device_backing(path).map_err(|source| {
                    PoolRuntimeError::Io {
                        operation: "classify Pool device backing",
                        path: path.clone(),
                        source,
                    }
                })? {
                    tidefs_pool_scan::PoolDeviceBacking::BlockDevice => DeviceBacking::BlockDevice,
                    tidefs_pool_scan::PoolDeviceBacking::RegularFileDev => {
                        DeviceBacking::RegularFileDev
                    }
                };
            devices.push(DeviceConfig {
                media_class: DeviceMediaClass::Ssd,
                path: path.clone(),
                backing,
                class: DeviceClass::Data,
                kind: DeviceKind::Block { path: path.clone() },
                encryption: None,
                compression: None,
            });
        }
        let config = PoolConfig {
            name: pool_name.to_string(),
            root_path: metadata_dir.to_path_buf(),
            devices,
        };
        let properties = PoolProperties {
            redundancy_policy,
            ..PoolProperties::default()
        };
        let pool = match mode {
            BlockDeviceOpenMode::Writable => Pool::create(config, properties, options)?,
            BlockDeviceOpenMode::ReadOnly => {
                Pool::open_read_only_existing(config, properties, options)?
            }
        };
        Self::open(pool)
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.root.generation
    }

    /// Observe the selected Pool composition without starting recovery.
    /// The caller must retain the admitted read-only roster for the read.
    /// An empty Store has no selected composition, even if it has bootstrap roots.
    pub fn inspect_selected_generation(pool: &Pool) -> Result<Option<u64>> {
        if !pool.is_read_only() {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "composition inspection requires a read-only Pool",
            ));
        }
        let Some((bytes, _)) =
            pool.get_with_current_receipt(DeviceIoClass::Data, canonical_pool_root_key())?
        else {
            return Ok(None);
        };
        let root = decode_pool_root(&bytes)?;
        if root.generation == 0 {
            return Err(PoolRuntimeError::CorruptRoot(
                "selected composition has generation zero",
            ));
        }
        Ok(Some(root.generation))
    }

    /// Identity of a new named dataset in the next Pool publication.
    /// Call under the exclusive Pool owner immediately before creating the
    /// dataset. An unpublished attempt never owns an externally visible ID.
    pub fn next_named_dataset_id(&self) -> Result<DatasetId> {
        let birth = next_generation(self.root.generation)?;
        let mut hash = blake3::Hasher::new_derive_key("tidefs:local-pool:named-dataset");
        hash.update(&self.pool.pool_guid());
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&hash.finalize().as_bytes()[..8]);
        bytes[8..].copy_from_slice(&birth.to_be_bytes());
        let id = DatasetId::from_bytes(bytes);
        if self.root.catalog.get_by_id(&id).is_some() {
            return Err(PoolRuntimeError::CorruptRoot("named dataset identity already allocated"));
        }
        Ok(id)
    }

    #[must_use]
    pub fn is_unpublished(&self) -> bool {
        self.root.generation == 0
            && self.root.catalog.entries().is_empty()
            && self.root.dataset_roots.is_empty()
    }

    #[must_use]
    pub fn publication_requires_reopen(&self) -> bool {
        self.pending_payload.fenced() || self.pool.mutation_requires_reopen()
    }

    /// Close, finite file drains and volume installation share the physical
    /// completion decision. The Store alone can prove that a refusal left
    /// no selecting effect. Loss of custody always revokes the import.
    #[cfg(target_os = "linux")]
    pub fn collect_hosted_placements(&mut self, body: &mut tidefs_local_object_store::pool::PendingHostBody)
        -> std::result::Result<Option<Vec<PlacementReceipt>>, StoreError>
    {
        let may_refuse = body.permits_unpublished_refusal();
        let result = self.pool.collect_host_graph(body);
        if result.is_err() && (!may_refuse || body.placement_outstanding() || self.publication_requires_reopen()) {
            self.pending_payload.fence();
        }
        result
    }

    /// Only a plain, independent buffered overwrite may use this window.
    /// This is a gate, not a byte grant: replace_filesystem must still
    /// price the actual claim against the live ledger under this owner.
    pub fn can_admit_checkpoint_successor(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.publisher.residual().is_some_and(|credit| credit.live())
                && self.pool.host_selector_busy() && !self.publication_requires_reopen()
                && self.pending_metadata.is_none() && self.can_protect_ordinary_root()
        }
        #[cfg(not(target_os = "linux"))]
        false
    }

    /// Finish a local carrier's final barrier after admission. A failed
    /// barrier leaves persistence uncertain for every carrier of this owner.
    /// Keep the member error; subsequent edits and flushes require reopen.
    pub fn finish_local_carrier_sync(&mut self) -> tidefs_local_object_store::Result<()> {
        self.pool.sync_all().inspect_err(|_| {
            self.pending_payload.fence();
        })
    }

    /// Capture the predecessor before committing one ordinary local file sync.
    pub fn local_file_sync_start(&self) -> LocalFileSyncStart {
        LocalFileSyncStart { generation: self.generation(), birth: self.raw_canonical_birth, source: None }
    }

    /// Named files use the same physical witness, but the committed cut
    /// must also have advanced this exact filesystem's selected reference.
    pub fn scoped_local_file_sync_start(&self, id: DatasetId) -> Option<LocalFileSyncStart> {
        if !self.can_project_filesystem(id) { return None; }
        let source = self.dataset_root(id)?;
        Some(LocalFileSyncStart { source: Some(source), ..self.local_file_sync_start() })
    }

    /// The commit tail can add work. Keep the full barrier unless a new
    /// selection covers the exact Store frontier after that tail.
    pub fn finish_local_file_sync(
        &mut self, prior: Option<LocalFileSyncStart>,
    ) -> tidefs_local_object_store::Result<()> {
        if let Some(selected) = self.raw_canonical_birth.filter(|&selected| {
            self.external_mutation_deadline.is_none() && !self.publication_requires_reopen()
                && prior.as_ref().is_some_and(|prior| prior.birth != Some(selected)
                    && prior.generation.checked_add(1) == Some(self.generation())
                    && prior.source.is_none_or(|source| self.dataset_root(source.dataset_id).is_some_and(|next| {
                        next.dataset_id == source.dataset_id && next.kind == source.kind
                            && next.semantic_generation > source.semantic_generation
                    })))
        }) {
            if self.pool.try_reuse_scoped_file_barrier(selected).inspect_err(|_| {
                self.pending_payload.fence();
            })? {
                return Ok(());
            }
        }
        self.finish_local_carrier_sync()
    }

    fn finish_clean_volume_sync(&mut self) -> tidefs_local_object_store::Result<()> {
        self.finish_local_carrier_sync()?;
        self.pool.verify_clean_raw_volume_receipts()
    }

    /// Keep a carrier retry on the existing owner and under its finite budget.
    /// The Store decides which transfers qualify; a publication fence wins.
    #[must_use]
    pub fn raw_retirement_retryable(&self, error: &PoolRuntimeError) -> bool {
        !self.publication_requires_reopen()
            && matches!(error, PoolRuntimeError::Store(error) if error.raw_retirement_transfer_retryable())
    }

    /// Attach the renewable deadline of an externally committed writer lease.
    pub fn install_external_mutation_deadline(
        &mut self,
        deadline: ExternalMutationDeadline,
    ) -> Result<()> {
        if !deadline.is_live() {
            return Err(PoolRuntimeError::ExternalMutationAuthorityExpired {
                operation: "install external mutation authority",
            });
        }
        self.ensure_publishable()?;
        self.external_mutation_deadline = Some(deadline);
        Ok(())
    }

    /// External authorities have independent fencing and cannot use a local
    /// read-only rebuild projection for session operations.
    #[must_use]
    pub fn has_external_mutation_authority(&self) -> bool {
        self.external_mutation_deadline.is_some()
    }

    /// Refuse an operation after the external writer authority has expired.
    /// Local owners have no installed deadline and remain independent of
    /// membership or lease services.
    pub fn ensure_external_mutation_authority(&self, operation: &'static str) -> Result<()> {
        if self
            .external_mutation_deadline
            .as_ref()
            .is_some_and(|deadline| !deadline.is_live())
        {
            Err(PoolRuntimeError::ExternalMutationAuthorityExpired { operation })
        } else {
            Ok(())
        }
    }

    /// Synchronously expire the installed writer authority.
    pub fn fence_external_mutation_authority(&self) {
        if let Some(deadline) = &self.external_mutation_deadline {
            deadline.fence();
        }
    }

    #[must_use]
    pub fn committed_dataset_catalog(&self) -> CommittedDatasetCatalog {
        self.committed_catalog.clone()
    }

    #[must_use]
    pub fn dataset_catalog(&self) -> &DatasetCatalog {
        self.pending_metadata
            .as_ref()
            .map(|candidate| &candidate.catalog)
            .unwrap_or(&self.root.catalog)
    }

    /// Stage catalog changes without changing live reopen authority. The
    /// candidate becomes visible only after `publish_metadata` succeeds.
    pub fn dataset_catalog_mut(&mut self) -> Result<&mut DatasetCatalog> {
        self.ensure_publishable()?;
        self.ensure_metadata_candidate();
        Ok(&mut self
            .pending_metadata
            .as_mut()
            .ok_or(PoolRuntimeError::CorruptRoot(
                "metadata candidate disappeared",
            ))?
            .catalog)
    }

    #[must_use]
    pub fn pool_properties(&self) -> &PropertySet {
        &self.root.pool_properties.value
    }

    /// Select a complete Pool property set without staging it in another
    /// writer's catalog transaction.
    pub fn replace_pool_properties(&mut self, properties: PropertySet) -> Result<()> {
        self.ensure_publishable()?;
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before changing Pool properties",
            ));
        }
        let mut next = self.root.clone();
        next.pool_properties = RootProperties::new(properties);
        next.generation = next_generation(next.generation)?;
        self.publish_administrative_root(next)?;
        self.apply_parity_worker_policy();
        Ok(())
    }

    fn property_edit_catalog(&self) -> Result<&DatasetCatalog> {
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::UnsupportedDatasetProperties(
                "publish or discard pending metadata before editing dataset properties",
            ));
        }
        Ok(&self.root.catalog)
    }

    /// Prepare against this selection only. Repeat after writable recovery.
    pub fn prepare_dataset_property_edit(
        &self,
        path: &str,
        def: &PropertyDefinitionV1,
        value: &PropertyValue,
    ) -> Result<Option<PropertySet>> {
        Ok(self.property_edit_catalog()?.prepare_property_edit(path, def, value)?)
    }

    /// Publish an edit against the selected catalog without ever installing
    /// it as a pending transaction for a file checkpoint or a volume flush.
    pub fn replace_dataset_properties(&mut self, path: &str, props: &PropertySet) -> Result<()> {
        self.ensure_publishable()?;
        let next = self.plan_dataset_property_replacement(path, props)?;
        self.publish_administrative_root(next)
    }

    fn plan_dataset_property_replacement(&self, path: &str, props: &PropertySet) -> Result<CanonicalPoolRoot> {
        let catalog = self.property_edit_catalog()?.with_properties(path, props)?;
        let mut next = self.root.clone();
        next.catalog = RootCatalog::new(catalog);
        next.generation = next_generation(next.generation)?;
        Ok(next)
    }

    /// Admit a changed catalog row against the exact typed volume while the
    /// fixed-roster owner holds an inspection claim. No change opens no writer.
    pub fn check_volume_property_edit(
        &self,
        path: &str,
        def: &PropertyDefinitionV1,
        value: &PropertyValue,
    ) -> Result<Option<VolumePropertyEditAdmission>> {
        Ok(self.plan_volume_property_edit(path, def, value)?.map(|(admitted, _)| admitted))
    }

    fn plan_volume_property_edit(
        &self,
        path: &str,
        def: &PropertyDefinitionV1,
        value: &PropertyValue,
    ) -> Result<Option<(VolumePropertyEditAdmission, CanonicalPoolRoot)>> {
        let Some(props) = self.prepare_dataset_property_edit(path, def, value)? else {
            return Ok(None);
        };
        let volume = self.open_volume(path)?;
        let admitted = VolumePropertyEditAdmission {
            volume: volume.committed_reference,
            replacement: props.to_key_value_blob(),
        };
        let next = self.plan_dataset_property_replacement(path, &props)?;
        self.validate_root_candidate(&next)?;
        Ok(Some((admitted, next)))
    }

    /// Change only the admitted row under the recovered exported Pool claim.
    pub fn apply_admitted_volume_property_edit(
        &mut self,
        path: &str,
        def: &PropertyDefinitionV1,
        value: &PropertyValue,
        admitted: VolumePropertyEditAdmission,
    ) -> Result<Option<DatasetId>> {
        self.ensure_publishable()?;
        let plan = |runtime: &Self| {
            let Some((observed, next)) = runtime.plan_volume_property_edit(path, def, value)? else {
                return Ok(None);
            };
            if observed != admitted {
                return Err(PoolRuntimeError::UnsupportedDatasetProperties(
                    "volume identity or property replacement changed during writable recovery",
                ));
            }
            Ok(Some(next))
        };
        let Some(mut next) = plan(self)? else { return Ok(None) };
        if self.exported_named_history_overflow() {
            drop(next);
            self.checkpoint_exported_named_history()?;
            let Some(settled) = plan(self)? else { return Ok(None) };
            next = settled;
        }
        self.publish_administrative_root(next)?;
        Ok(Some(admitted.volume.dataset_id))
    }

    /// Abandon the caller's staged catalog transaction without
    /// changing the live canonical Pool composition.
    pub fn discard_metadata_candidate(&mut self) {
        self.pending_metadata = None;
    }

    #[must_use]
    pub fn dataset_root(&self, id: DatasetId) -> Option<DatasetRootRef> {
        self.root.dataset_roots.get(&id)
    }

    /// Unwritten bytes held by this filesystem in the selected Pool root.
    /// A filesystem with no reservation has no entry in the index.
    #[must_use]
    pub fn filesystem_reserved_bytes(&self, id: DatasetId) -> u64 {
        self.root.file_reservations.bytes.get(&id).copied().unwrap_or(0)
    }

    /// Construct the exact immutable reference used by canonical dataset and
    /// snapshot roots. This does not write or publish the object.
    #[must_use]
    pub fn dataset_root_reference(
        id: DatasetId,
        kind: DatasetRootKind,
        semantic_generation: u64,
        bytes: &[u8],
    ) -> DatasetRootRef {
        make_dataset_root_ref(id, kind, semantic_generation, bytes)
    }

    /// Write and sync an immutable semantic root before a later snapshot-root
    /// publication makes it reachable. The caller must publish the returned
    /// reference only through a canonical Pool-root transition.
    pub fn prepare_snapshot_source_root(
        &mut self,
        id: DatasetId,
        kind: DatasetRootKind,
        semantic_generation: u64,
        bytes: &[u8],
    ) -> Result<DatasetRootRef> {
        self.ensure_publishable()?;
        if kind == DatasetRootKind::Snapshot {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source root cannot itself be a snapshot",
            ));
        }
        let reference = make_dataset_root_ref(id, kind, semantic_generation, bytes);
        self.stage_immutable_dependencies(&[(reference.object_key, bytes)])?;
        Ok(reference)
    }

    /// Load and checksum-validate one canonical typed snapshot root.
    pub fn load_snapshot_root(&self, id: DatasetId) -> Result<SnapshotRoot> {
        let reference = self
            .root
            .dataset_roots
            .get(&id)
            .ok_or(PoolRuntimeError::MissingRoot(id))?;
        if reference.kind != DatasetRootKind::Snapshot {
            return Err(PoolRuntimeError::WrongRootType {
                dataset_id: id,
                expected: DatasetRootKind::Snapshot,
                actual: reference.kind,
            });
        }
        let root = decode_snapshot_root(&load_immutable_object(&self.pool, reference)?)?;
        if root.snapshot_generation != reference.semantic_generation {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot generation differs from its typed reference",
            ));
        }
        Ok(root)
    }

    /// Raw Pool access for dataset engines. Canonical catalog and semantic-root
    /// publication remains private to this owner; callers use this only for
    /// engine-owned transaction, content, maintenance, and recovery objects.
    #[must_use]
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Start a transient claim for one dataset's outstanding payload writes.
    pub fn payload_claim(&self) -> PayloadClaim {
        PayloadClaim::new(&self.pending_payload)
    }

    /// One canonical root in the same units as a dirty writer's claim.
    pub fn canonical_root_append_cost(&self) -> u64 {
        self.pending_payload.root_price()
    }

    /// The selected root's append price on the current placement roster.
    /// A rebuild can join a replacement after the predecessor price was
    /// cached, without changing the encoded length of the selected root.
    pub fn canonical_root_append_cost_on_current_roster(&self) -> Result<u64> {
        Ok(self.pool.data_object_append_cost(self.canonical_root_len)?)
    }

    /// Check the ordinary admission floor before selecting a rebuilt raw pair.
    /// All selected file grants remain liabilities on the successor.
    pub fn finish_missing_member_rebuild(
        &mut self,
        missing_device_guid: [u8; 16],
        minimum_buffered_claim: tidefs_local_object_store::Result<u64>,
    ) -> Result<tidefs_local_object_store::pool::DeviceReplacementResult> {
        let held = self.held_administrative_payload_bytes();
        let has_selected_file_grant = self.root.file_reservations.total != 0;
        Ok(self.pool.finish_missing_member_rebuild(missing_device_guid, has_selected_file_grant, || {
            let held = match held {
                Ok(held) => held,
                Err(PoolRuntimeError::Store(error)) => return Err(error),
                Err(_) => return Err(StoreError::NoSpace),
            };
            minimum_buffered_claim?.checked_add(held).ok_or(StoreError::NoSpace)
        })?)
    }

    /// Return the current physical capacity owned by the opened Pool.
    ///
    /// Filesystem and volume carriers sharing this runtime therefore observe
    /// the same allocator state without copying counters into either dataset
    /// engine.
    pub fn physical_capacity(&self) -> Result<PoolPhysicalCapacity> {
        self.capacity_after_claims(self.pending_payload.total())
    }

    /// Capacity for new allocations, not for conversion of an existing grant.
    /// A dirty filesystem may still recover its selected grant. Only its growth
    /// over that grant is an additional liability; detached grants remain held.
    /// Supply at most one live projection per dirty filesystem.
    pub fn unreserved_capacity(
        &self,
        dirty: impl Iterator<Item = (DatasetId, u64)>,
    ) -> Result<PoolPhysicalCapacity> {
        self.capacity_after_claims(self.unreserved_claims(dirty)?)
    }

    /// Total and unreserved bytes for mounted reporting; avoids diagnostic stats.
    pub fn unreserved_space(
        &self,
        dirty: impl Iterator<Item = (DatasetId, u64)>,
    ) -> Result<(u64, u64)> {
        let claimed = self.unreserved_claims(dirty)?;
        let (total, used) = self.pool.space_geometry();
        Ok((total, self.available_after_claims(total, used, claimed)?))
    }

    fn unreserved_claims(&self, dirty: impl Iterator<Item = (DatasetId, u64)>) -> Result<u64> {
        let promised = dirty.fold(self.root.file_reservations.total, |sum, (id, live)| {
            sum.saturating_add(live.saturating_sub(self.filesystem_reserved_bytes(id)))
        });
        Ok(self.pending_payload.total().saturating_add(self.file_append_floor(promised)?))
    }

    // A publisher may spend its own reservation. External observers and new
    // requests may not spend anyone's. Never acquire the claim lock here.
    fn capacity_after_claims(&self, claimed: u64) -> Result<PoolPhysicalCapacity> {
        let stats = self.pool.pool_stats();
        if stats.used_bytes > stats.total_capacity_bytes
            || stats.available_bytes != stats.total_capacity_bytes.saturating_sub(stats.used_bytes)
        {
            return Err(PoolRuntimeError::InvalidCapacityGeometry {
                total_bytes: stats.total_capacity_bytes,
                used_bytes: stats.used_bytes,
                available_bytes: stats.available_bytes,
            });
        }
        Ok(PoolPhysicalCapacity {
            total_bytes: stats.total_capacity_bytes,
            used_bytes: stats.used_bytes,
            available_bytes: self.available_after_claims(stats.total_capacity_bytes, stats.used_bytes, claimed)?,
            object_count: stats.object_count,
        })
    }

    fn available_after_claims(&self, total: u64, used: u64, claimed: u64) -> Result<u64> {
        let available = total.checked_sub(used).ok_or(PoolRuntimeError::InvalidCapacityGeometry {
            total_bytes: total, used_bytes: used, available_bytes: 0,
        })?;
        Ok(available.min(self.pool.raw_data_append_credit()?.unwrap_or(available)).saturating_sub(claimed))
    }

    /// Charge an immediate operation against capacity not already held by dirty datasets.
    /// Immutable data, map metadata and media placement still use the real allocator.
    pub fn ensure_physical_capacity(&self, requested_bytes: u64) -> Result<()> {
        self.check_payload_capacity(
            requested_bytes,
            self.pending_payload.total(),
            requested_bytes,
        )
    }

    // A grant's face value omits the Pool record and placement receipts. Price
    // a fresh object per filesystem accounting block, including a short tail.
    // The durable ledger stays logical; pricing follows the current layout.
    fn file_append_floor(&self, bytes: u64) -> Result<u64> {
        if bytes == 0 {
            return Ok(0);
        }
        let block = tidefs_space_accounting::StatfsResult::DEFAULT_BLOCK_SIZE;
        let tail = bytes % block;
        let tail_cost = if tail == 0 { 0 } else { self.pool.data_object_append_cost(tail)? };
        (bytes / block)
            .checked_mul(self.pool.data_object_append_cost(block)?)
            .and_then(|n| n.checked_add(tail_cost))
            .ok_or(PoolRuntimeError::PhysicalNoSpace { requested_bytes: bytes, available_bytes: 0 })
    }

    /// Before extending an already dirty conversion, see whether both the
    /// selected grant and another turn of this size can survive its staging.
    /// A false result asks the caller to close only already admitted work.
    #[doc(hidden)]
    pub fn admit_filesystem_conversion_extension(
        &self,
        dataset: DatasetId,
        siblings: impl Iterator<Item = (DatasetId, u64)>,
        claim: &PayloadClaim,
        bytes: u64,
    ) -> Result<bool> {
        if !self.can_protect_ordinary_root() || !self.may_drain_mounted_volume()
            || dataset != ROOT_DATASET_ID
        {
            return Ok(true);
        }
        claim.check_owner(self, dataset)?;
        let grants = self.other_file_reservations(dataset, siblings)
            .and_then(|peers| peers.checked_add(self.filesystem_reserved_bytes(dataset)))
            .ok_or(StoreError::NoSpace)?;
        let existing = self.held_payload_with_grants(grants)?;
        let batch = bytes.checked_add(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)
            .ok_or(StoreError::NoSpace)?;
        let protected = existing.checked_sub(claim.reserved_bytes()).ok_or(StoreError::NoSpace)?;
        let demand = protected.checked_add(batch).and_then(|n| n.checked_add(batch))
            .ok_or(StoreError::NoSpace)?;
        Ok(self.pool.raw_checkpoint_payload_limit(1)?.is_none_or(|room| room >= demand))
    }

    // A volume cannot convert a file grant. Preserve the same floor
    // during admission, receipt refill and either publication path.
    fn volume_write_file_floor(&self) -> Result<u64> {
        let unwritten = self.root.file_reservations.total;
        self.file_append_floor(unwritten)?
            .checked_add(self.pool.file_conversion_workspace(unwritten))
            .ok_or(PoolRuntimeError::Bounds)
    }

    // Keep shared headroom for a main-filesystem conversion batch and its
    // selector. This is not a request-size limit or a fit guarantee for
    // a larger manifest; the exact publisher still checks the closure.
    fn independent_file_grant_floor(&self, unwritten: u64) -> Result<u64> {
        let backing = self.file_append_floor(unwritten)?;
        if unwritten == 0 || !self.can_protect_ordinary_root() {
            return Ok(backing);
        }
        const CONVERSION_WINDOW_BYTES: u64 = 1 << 20;
        let one_batch = self.file_append_floor(unwritten.min(CONVERSION_WINDOW_BYTES))?;
        backing.checked_add(one_batch)
            .and_then(|bytes| bytes.checked_add(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES))
            .ok_or(PoolRuntimeError::Bounds)
    }

    fn file_claim_grant_floor(&self, unwritten: u64, independent: bool) -> Result<u64> {
        if !independent {
            return self.file_append_floor(unwritten);
        }
        let floor = self.independent_file_grant_floor(unwritten)?;
        if unwritten == 0 || !self.can_protect_ordinary_root() {
            return Ok(floor);
        }
        // The independent writer's selecting work is separate from the
        // protected conversion's selecting closure.
        floor.checked_add(tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)
            .ok_or(PoolRuntimeError::Bounds)
    }

    // A writer can only convert unwritten ranges in its own dataset. Other
    // datasets keep the greater of their selected and live grants until commit.
    fn other_file_reservations(
        &self,
        id: DatasetId,
        mut dirty_siblings: impl Iterator<Item = (DatasetId, u64)>,
    ) -> Option<u64> {
        let selected = self.root.file_reservations.total - self.filesystem_reserved_bytes(id);
        dirty_siblings.try_fold(selected, |sum, (sibling, live)| {
            debug_assert_ne!(sibling, id);
            sum.checked_add(live.saturating_sub(self.filesystem_reserved_bytes(sibling)))
        })
    }

    /// Reject a restored grant that cannot coexist with the other selected
    /// grants even if all of the Pool's data capacity were usable. This is
    /// a read-only ceiling, not a writable placement or free-space check.
    pub fn check_restored_file_reservations_fit(&self, id: DatasetId, restored: u64) -> Result<()> {
        let other = self.root.file_reservations.total - self.filesystem_reserved_bytes(id);
        let (capacity, _) = self.pool.space_geometry();
        let available = capacity.saturating_sub(other);
        if restored > available {
            return Err(PoolRuntimeError::PhysicalNoSpace {
                requested_bytes: restored,
                available_bytes: available,
            });
        }
        Ok(())
    }

    /// Admit new UNWRITTEN bytes before the filesystem mutates its extents.
    /// Replace this dataset's selected subtotal with its live projection. An
    /// independently published sibling must cover its selected root *and* any
    /// unpublished growth; an unpublished release is not spendable here.
    pub fn check_unwritten_growth(
        &self,
        id: DatasetId,
        live: u64,
        growth: u64,
        dirty_siblings: impl Iterator<Item = (DatasetId, u64)>,
    ) -> Result<()> {
        let no_space = || PoolRuntimeError::PhysicalNoSpace {
            requested_bytes: growth,
            available_bytes: 0,
        };
        let before = self.other_file_reservations(id, dirty_siblings)
            .and_then(|n| n.checked_add(live))
            .ok_or_else(no_space)?;
        let before_cost = self.independent_file_grant_floor(before)?;
        let after_cost = self.independent_file_grant_floor(before.checked_add(growth).ok_or_else(no_space)?)?;
        let protected = self.pending_payload.total().checked_add(before_cost).ok_or_else(no_space)?;
        self.check_payload_capacity(after_cost - before_cost, protected, growth)
    }

    fn check_payload_capacity(
        &self,
        data_bytes: u64,
        other_claims: u64,
        request: u64,
    ) -> Result<()> {
        if data_bytes == 0 {
            return Ok(());
        }
        let available = self.capacity_after_claims(other_claims)?.available_bytes;
        let no_space = || PoolRuntimeError::PhysicalNoSpace {
            requested_bytes: request,
            available_bytes: available,
        };
        if data_bytes > available {
            return Err(no_space());
        }
        match self
            .pool
            .check_data_claim_admission(other_claims + data_bytes)
        {
            Ok(()) => Ok(()),
            Err(StoreError::NoSpace) => Err(no_space()),
            Err(error) => Err(PoolRuntimeError::Store(error)),
        }
    }

    /// Mutable raw Pool access for dataset-owned objects. Callers must publish
    /// any root that makes those objects reachable through this runtime.
    pub fn pool_mut(&mut self) -> &mut Pool {
        &mut self.pool
    }

    /// Consume the semantic owner after all front ends are closed.
    #[must_use]
    pub fn into_pool(self) -> Pool {
        self.pool
    }

    /// Recheck that the mounted filesystem reference is still selected on
    /// media before giving rebuild readers a view outside the writer turn.
    /// A recoverable prepare is not current authority for a new reader.
    pub fn verify_missing_member_dataset_root(&self, id: DatasetId) -> Result<Option<DatasetRootRef>> {
        let Some(reference) = self.dataset_root(id)
            .filter(|reference| reference.kind == DatasetRootKind::Filesystem) else { return Ok(None); };
        let Some((bytes, _)) = self.pool.get_with_current_receipt(
            DeviceIoClass::Data, canonical_pool_root_key(),
        )? else { return Err(PoolRuntimeError::CorruptRoot("rebuild read admission lost the selected Pool root")); };
        let selected = decode_pool_root(&bytes)?;
        if selected.generation != self.root.generation || selected.dataset_roots.get(&id) != Some(reference) {
            return Err(PoolRuntimeError::CorruptRoot("rebuild read admission found a different selected dataset root"));
        }
        Ok(Some(reference))
    }

    /// Load and verify the exact immutable semantic root selected by the Pool
    /// root. A reused filesystem slot or newer unreferenced object cannot
    /// change the result.
    pub fn load_dataset_root(&self, id: DatasetId, kind: DatasetRootKind) -> Result<Vec<u8>> {
        let reference = self
            .root
            .dataset_roots
            .get(&id)
            .ok_or(PoolRuntimeError::MissingRoot(id))?;
        if reference.kind != kind {
            return Err(PoolRuntimeError::WrongRootType {
                dataset_id: id,
                expected: kind,
                actual: reference.kind,
            });
        }
        load_immutable_object(&self.pool, reference)
    }

    /// Load one exact immutable semantic root by its captured reference.
    /// Unlike `load_dataset_root`, this is independent of the dataset's newer
    /// current root in the canonical table.
    pub fn load_root_reference(&self, reference: DatasetRootRef) -> Result<Vec<u8>> {
        if reference.kind == DatasetRootKind::Snapshot {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source root cannot itself be a snapshot",
            ));
        }
        load_immutable_object(&self.pool, reference)
    }

    /// Immutable object keys reachable through canonical Pool-owned roots.
    ///
    /// Filesystem transaction/content descendants remain owned by the
    /// filesystem retention walker. Volume maps and chunks are Pool-runtime
    /// objects, so this method validates and includes their complete immutable
    /// graphs for both current volume roots and captured volume snapshots.
    pub fn canonical_root_object_keys(&self) -> Result<Vec<ObjectKey>> {
        canonical_root_object_keys_for(&self.pool, &self.root)
    }

    /// Retain the selected filesystem's semantic root and any canonical
    /// snapshot source for that dataset. This does not walk file or volume data.
    pub fn filesystem_semantic_root_keys(&self, id: DatasetId) -> Result<Vec<ObjectKey>> {
        let mut keys = Vec::new();
        visit_canonical_semantic_roots(&self.pool, &self.root, |reference| {
            if reference.kind == DatasetRootKind::Filesystem && reference.dataset_id == id {
                keys.push(reference.object_key);
            }
            Ok(())
        })?;
        Ok(keys)
    }

    /// Publish one exact semantic root through the current catalog. The
    /// immutable semantic object becomes durable before the canonical root.
    pub fn publish_dataset_root(
        &mut self,
        id: DatasetId,
        kind: DatasetRootKind,
        semantic_generation: u64,
        bytes: &[u8],
    ) -> Result<DatasetRootRef> {
        self.publish_dataset_root_with_ref(id, kind, bytes, || {
            make_dataset_root_ref(id, kind, semantic_generation, bytes)
        })
    }

    /// The caller must supply the exact reference to these bytes.
    fn publish_dataset_root_with_ref(
        &mut self,
        id: DatasetId,
        kind: DatasetRootKind,
        bytes: &[u8],
        reference: impl FnOnce() -> DatasetRootRef,
    ) -> Result<DatasetRootRef> {
        self.ensure_publishable()?;
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before a dataset root",
            ));
        }
        self.root.catalog.checked()?.validate_kind(id, kind)?;
        let reference = reference();
        debug_assert_eq!((reference.dataset_id, reference.kind), (id, kind));
        let mut next = self.next_dataset_root(reference)?;
        self.check_root_for_selection(&mut next)?;
        self.stage_immutable_dependencies(&[(reference.object_key, bytes)])?;
        self.publish_root(next)?;
        Ok(reference)
    }

    /// Capture the selected filesystem root before preparing a replacement.
    /// This serial path is local to one writable raw singleton.
    pub fn capture_filesystem_root_replacement(
        &self,
        id: DatasetId,
    ) -> Result<FilesystemRootReplacement> {
        self.ensure_publishable()?;
        if self.pool.is_read_only() || self.external_mutation_deadline.is_some() {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "serial replacement requires a local writable raw singleton",
            ));
        }
        // Published and opened roots already validate catalog/type equality.
        let source = self.root.dataset_roots.get(&id).ok_or(PoolRuntimeError::MissingRoot(id))?;
        if source.kind != DatasetRootKind::Filesystem {
            return Err(PoolRuntimeError::WrongRootType {
                dataset_id: id, expected: DatasetRootKind::Filesystem, actual: source.kind,
            });
        }
        let selection = self.bound_singleton()
            .ok_or(PoolRuntimeError::InvalidFilesystem("no exact settled canonical selection for rebake"))?;
        Ok(FilesystemRootReplacement {
            owner: Arc::clone(&self.pending_payload),
            attempt: Arc::new(()),
            generation: self.root.generation,
            placement_epoch: self.pool.placement_epoch(),
            source,
            selection,
        })
    }

    fn is_current_filesystem_replacement(&self, captured: &FilesystemRootReplacement) -> bool {
        Arc::ptr_eq(&captured.owner, &self.pending_payload)
            && captured.generation == self.root.generation
            && captured.placement_epoch == self.pool.placement_epoch()
            && self.dataset_root(captured.source.dataset_id) == Some(captured.source)
            && self.bound_singleton() == Some(captured.selection)
    }

    /// Return the exact predecessor of a still-current replacement capture.
    /// This is a local check, not a member read or authority to publish.
    pub fn filesystem_replacement_source(
        &self,
        captured: &FilesystemRootReplacement,
    ) -> Option<DatasetRootRef> {
        self.is_current_filesystem_replacement(captured).then_some(captured.source)
    }

    /// Price and reserve both immutable seals and the final root on the same
    /// capture. The successor lengths include the typed filesystem root.
    /// This does not stage bytes or authorize selecting the successor.
    pub fn reserve_cold_filesystem_replacement(
        &mut self,
        captured: &FilesystemRootReplacement,
        leaf_and_layout: [usize; 2],
        successor: &[usize],
        marker_credit: &mut ReplacementCommitCredit,
    ) -> Result<bool> {
        self.ensure_publishable()?;
        if !self.is_current_filesystem_replacement(captured) || self.pending_metadata.is_some() {
            return Ok(false);
        }
        let Some(protected) = self.protected_ordinary_root_bytes()? else { return Ok(false); };
        // The replacement changes one existing fixed-width dataset row;
        // its values do not change the canonical encoding length.
        let mut next = self.next_dataset_root(captured.source)?;
        let canonical = self.quote_dataset_root_replacement(&mut next);
        let Some((receipts, bytes)) = self.pool.quote_cold_replacement_append(
            leaf_and_layout, successor, canonical,
        )? else { return Ok(false); };
        Ok(self.pool.reserve_cold_replacement_receipts(
            captured.selection, receipts, bytes, protected, marker_credit,
        )?)
    }

    /// Seal immutable dependencies using ordinary Data credit, while leaving
    /// foreground claims and selected file reservations untouched. `None`
    /// defers stale captures, unready authority, or an unfunded stage.
    /// The caller still verifies file semantics and separately publishes.
    pub fn stage_filesystem_replacement_dependencies(
        &mut self,
        captured: &FilesystemRootReplacement,
        entries: &[(ObjectKey, &[u8])],
        staging_credit: &mut ReplacementCommitCredit,
    ) -> Result<Option<Vec<PlacementReceipt>>> {
        Ok(self.seal_filesystem_replacement_dependencies(captured, entries, staging_credit)?.map(|seal| seal.placements))
    }

    fn seal_filesystem_replacement_dependencies(
        &mut self,
        captured: &FilesystemRootReplacement,
        entries: &[(ObjectKey, &[u8])],
        staging_credit: &mut ReplacementCommitCredit,
    ) -> Result<Option<tidefs_local_object_store::pool::SealedReplacementDependencies>> {
        self.ensure_publishable()?;
        if !self.is_current_filesystem_replacement(captured) || self.pending_metadata.is_some() {
            return Ok(None);
        }
        let protected = self.protected_ordinary_root_bytes()?.ok_or(
            PoolRuntimeError::InvalidFilesystem("serial replacement requires a local raw singleton"),
        )?;
        Ok(self.pool.stage_canonical_replacement_dependencies(captured.selection, entries, protected, staging_credit)?)
    }

    /// Seal a leaf and the immutable object that names its exact receipt.
    /// This does not select a filesystem root or release foreground credit.
    pub fn stage_filesystem_replacement_with_parent(
        &mut self,
        captured: &FilesystemRootReplacement,
        leaf: (ObjectKey, &[u8]),
        parent: ObjectKey,
        staging_credit: &mut ReplacementCommitCredit,
        encode: impl FnMut(tidefs_local_object_store::pool::PrepublicationLeaf) -> Vec<u8>,
    ) -> Result<Option<Vec<PlacementReceipt>>> {
        self.ensure_publishable()?;
        if !self.is_current_filesystem_replacement(captured) || self.pending_metadata.is_some() {
            return Ok(None);
        }
        let protected = self.protected_ordinary_root_bytes()?.ok_or(
            PoolRuntimeError::InvalidFilesystem("serial replacement requires a local raw singleton"),
        )?;
        Ok(self.pool.stage_canonical_replacement_with_parent(captured.selection, leaf, parent, protected, staging_credit, encode)?.map(|seal| seal.placements))
    }

    /// Seal authenticated filesystem transaction objects and the corresponding
    /// typed root as one protected batch. The caller authenticates and validates
    /// the semantic bytes. Neither staging nor the returned receipt selects it.
    pub fn stage_filesystem_replacement_root(
        &mut self,
        captured: &FilesystemRootReplacement,
        semantic_generation: u64,
        bytes: &[u8],
        metadata: &[(ObjectKey, &[u8])],
        staging_credit: &mut ReplacementCommitCredit,
    ) -> Result<Option<StagedFilesystemReplacement>> {
        if semantic_generation <= captured.source.semantic_generation {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "replacement must advance the captured filesystem generation",
            ));
        }
        // Count the typed root itself, and refuse before hashing or allocating
        // for an oversized submission.
        if metadata.is_empty()
            || metadata.len() >= Pool::MAX_REPLACEMENT_STAGING_OBJECTS
            || metadata.iter().fold(bytes.len(), |n, (_, payload)| n.saturating_add(payload.len()))
                > Pool::MAX_REPLACEMENT_STAGING_PAYLOAD_BYTES
        {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "replacement transaction metadata does not fit one batch",
            ));
        }
        let reference = make_dataset_root_ref(
            captured.source.dataset_id, DatasetRootKind::Filesystem, semantic_generation, bytes,
        );
        let mut entries = Vec::with_capacity(metadata.len() + 1);
        entries.extend_from_slice(metadata);
        entries.push((reference.object_key, bytes));
        let Some(mut seal) = self.seal_filesystem_replacement_dependencies(captured, &entries, staging_credit)? else {
            return Ok(None);
        };
        let receipt = seal.placements.pop().ok_or(PoolRuntimeError::CorruptRoot(
            "staged filesystem root lacks placement receipt",
        ))?;
        let mut records = Vec::with_capacity(entries.len());
        if !self.pool.visit_raw_replacement_records(
            entries.iter().map(|(key, _)| *key),
            |key, birth| {
                records.push((key, birth));
                true
            },
        ) {
            // Refuse to construct a staging witness without exact live births.
            return Ok(None);
        }
        Ok(Some(StagedFilesystemReplacement {
            attempt: Arc::clone(&captured.attempt),
            reference,
            receipt,
            predecessor: seal.predecessor,
            records,
        }))
    }

    /// Quote the staged typed-root reread without touching the member.
    /// Reserve this separately from signed dependency validation and the
    /// canonical selector. Selection rechecks the exact pair and the cost.
    pub fn quote_filesystem_replacement_read(
        &self,
        captured: &FilesystemRootReplacement,
        staged: &StagedFilesystemReplacement,
    ) -> Option<ReplacementReadCredit> {
        if !self.is_current_filesystem_replacement(captured)
            || !Arc::ptr_eq(&captured.attempt, &staged.attempt)
        {
            return None;
        }
        let (_, birth) = staged.records.last()?;
        self.pool.raw_replacement_read_bound(&staged.receipt, *birth)
    }

    /// Select one already verified and staged filesystem-root replacement.
    /// The caller still owns semantic validation, staging admission, mounted
    /// view withdrawal, and the lifetime of the predecessor's allocations.
    /// Selection reports why it stopped without another member probe. Once
    /// the final reread is charged, no later result refunds its reserve.
    pub fn publish_filesystem_root_replacement(
        &mut self,
        captured: &FilesystemRootReplacement,
        staged: &StagedFilesystemReplacement,
        final_read_credit: &mut ReplacementReadCredit,
    ) -> Result<FilesystemReplacementOutcome> {
        self.publish_staged_filesystem_replacement(captured, staged, final_read_credit, None)
    }

    /// Select on the quiet singleton without borrowing from either reserve.
    /// A short grant does not issue member I/O or spend either balance.
    /// After read submission neither grant is refunded, even on failure.
    pub fn publish_filesystem_root_replacement_with_credit(
        &mut self,
        captured: &FilesystemRootReplacement,
        staged: &StagedFilesystemReplacement,
        final_read_credit: &mut ReplacementReadCredit,
        commit_credit: &mut ReplacementCommitCredit,
    ) -> Result<FilesystemReplacementOutcome> {
        self.publish_staged_filesystem_replacement(captured, staged, final_read_credit, Some(commit_credit))
    }

    fn publish_staged_filesystem_replacement(
        &mut self,
        captured: &FilesystemRootReplacement,
        staged: &StagedFilesystemReplacement,
        final_read_credit: &mut ReplacementReadCredit,
        commit_credit: Option<&mut ReplacementCommitCredit>,
    ) -> Result<FilesystemReplacementOutcome> {
        use FilesystemReplacementOutcome::*;

        self.ensure_publishable()?;
        if !Arc::ptr_eq(&captured.owner, &self.pending_payload)
            || !Arc::ptr_eq(&captured.attempt, &staged.attempt)
        {
            return Ok(WrongOwnerOrAttempt);
        }
        if !self.is_current_filesystem_replacement(captured) {
            return Ok(StaleCapture);
        }
        let replacement = staged.reference;
        if self.pending_metadata.is_some()
            || replacement.kind != DatasetRootKind::Filesystem
            || replacement.dataset_id != captured.source.dataset_id
            || replacement.semantic_generation <= captured.source.semantic_generation
        {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "replacement must advance only the captured filesystem root",
            ));
        }
        // Check the whole sealed batch before the strict typed-root reread.
        // This is not a check of the signed dependency graph or fresh media.
        let mut expected = staged.records.iter();
        if !self.pool.visit_raw_replacement_records(
            staged.records.iter().map(|(key, _)| *key),
            |key, birth| expected.next() == Some(&(key, birth)),
        ) {
            return Ok(EvidenceChanged);
        }
        let protected =
            self.protected_ordinary_root_bytes()?
                .ok_or(PoolRuntimeError::InvalidFilesystem(
                    "serial replacement requires a local raw singleton",
                ))?;
        if !self.pool.has_reserved_replacement_generation() {
            return Ok(ReceiptGenerationNotReserved);
        }
        // Staging appends the typed root after the transaction objects.
        let (_, birth) = staged.records.last().ok_or(PoolRuntimeError::CorruptRoot(
            "staged filesystem root lacks a raw record pair",
        ))?;
        let mut started = false;
        let (next, len, result) = if let Some(credit) = commit_credit {
            let Some(bound) = self.pool.raw_replacement_read_bound(&staged.receipt, *birth) else {
                return Ok(EvidenceChanged);
            };
            if bound.reads > final_read_credit.reads || bound.bytes > final_read_credit.bytes {
                return Ok(FinalReadNotFunded);
            }
            let mut next = self.next_dataset_root(replacement)?;
            self.check_root_for_selection(&mut next)?;
            let len = self.quote_dataset_root_replacement(&mut next);
            let commit = match self.pool.reserve_canonical_replacement(&staged.predecessor, len, protected, credit)? {
                ReplacementCommitAdmission::Reserved(commit) => commit,
                ReplacementCommitAdmission::Deferred(CanonicalRootReplacement::CommitNotFunded) => return Ok(CommitNotFunded),
                ReplacementCommitAdmission::Deferred(CanonicalRootReplacement::PredecessorNotAdmitted) => return Ok(CommitNotAdmitted),
                ReplacementCommitAdmission::Deferred(_) => return Err(PoolRuntimeError::CorruptRoot(
                    "unexpected refusal during filesystem replacement admission",
                )),
            };
            // No mutation is possible through the retained borrow. Reread
            // checks the same pair and debits its reserve before issuing.
            if let Some(outcome) = Self::check_final_replacement_read(commit.pool(), staged, *birth, final_read_credit)? {
                return Ok(outcome);
            }
            let result = commit.publish(&mut started, |frontiers| {
                next.member_next_records = frontiers;
                next.encode_for_selection()
            });
            (next, len, result)
        } else {
            if let Some(outcome) = Self::check_final_replacement_read(&self.pool, staged, *birth, final_read_credit)? {
                return Ok(outcome);
            }
            let mut next = self.next_dataset_root(replacement)?;
            self.check_root_for_selection(&mut next)?;
            let len = self.quote_dataset_root_replacement(&mut next);
            let result = self.pool.replace_canonical_root_if_current(
                &staged.predecessor, len, protected, &mut started, |frontiers| {
                    next.member_next_records = frontiers;
                    next.encode_for_selection()
                },
            );
            (next, len, result)
        };
        match result {
            Ok(CanonicalRootReplacement::StalePredecessor) => Ok(PredecessorChangedAfterFinalRead),
            Ok(CanonicalRootReplacement::PredecessorNotAdmitted) => Ok(PredecessorNotAdmittedAfterFinalRead),
            // From the admission check through this call, only reads of the
            // same Pool ran. A refusal here must not look like clean deferral.
            Ok(CanonicalRootReplacement::ReceiptGenerationNotReserved | CanonicalRootReplacement::CommitNotFunded) => Err(
                PoolRuntimeError::CorruptRoot("admission changed within filesystem replacement"),
            ),
            Ok(CanonicalRootReplacement::Selected { pool_barrier_complete }) => {
                self.finish_root_publication(next, len, pool_barrier_complete)?;
                Ok(Selected)
            }
            Err(error) if started => {
                self.pending_payload.fence();
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn check_final_replacement_read(
        pool: &Pool,
        staged: &StagedFilesystemReplacement,
        birth: RawReceiptIdentity,
        credit: &mut ReplacementReadCredit,
    ) -> Result<Option<FilesystemReplacementOutcome>> {
        use FilesystemReplacementOutcome::*;
        let bytes = match pool.reread_raw_replacement(&staged.receipt, birth, credit)? {
            ReplacementReread::PairChanged => return Ok(Some(EvidenceChanged)),
            ReplacementReread::InsufficientCredit => return Ok(Some(FinalReadNotFunded)),
            ReplacementReread::RejectedAfterDebit => return Ok(Some(FinalReadRejected)),
            ReplacementReread::Verified(bytes) => bytes,
        };
        let replacement = staged.reference;
        if make_dataset_root_ref(replacement.dataset_id, replacement.kind, replacement.semantic_generation, &bytes) != replacement {
            return Err(PoolRuntimeError::InvalidFilesystem("replacement is not an exact typed root"));
        }
        Ok(None)
    }

    fn next_dataset_root(&self, reference: DatasetRootRef) -> Result<CanonicalPoolRoot> {
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        next.dataset_roots.insert(reference.dataset_id, reference);
        Ok(next)
    }

    // Successors from next_dataset_root can only grow or shrink in these
    // two fixed-width row groups.
    fn quote_dataset_root_replacement(&self, next: &mut CanonicalPoolRoot) -> usize {
        next.member_next_records = self.pool.raw_member_next_records();
        if next.dataset_roots.len() == self.root.dataset_roots.len()
            && next.member_next_records.len() == self.root.member_next_records.len()
        {
            self.canonical_root_len as usize
        } else {
            next.encoded_len()
        }
    }

    fn publish_volume_writeback(
        &mut self,
        reference: DatasetRootRef,
        dependencies: &[(ObjectKey, &[u8])],
        protected_data: u64,
        publication: LocalVolumePublication,
        before_unscoped: &mut dyn FnMut(),
    ) -> Result<()> {
        let next = self.next_dataset_root(reference)?;
        self.select_volume_writeback(next, dependencies, protected_data, publication, before_unscoped)
    }

    fn select_volume_writeback(
        &mut self,
        mut next: CanonicalPoolRoot,
        dependencies: &[(ObjectKey, &[u8])],
        protected_data: u64,
        publication: LocalVolumePublication,
        before_unscoped: &mut dyn FnMut(),
    ) -> Result<()> {
        self.check_root_for_selection(&mut next)?;
        let len = self.quote_dataset_root_replacement(&mut next);
        // A local sibling of a quorum-bound volume can write without a
        // per-volume quorum, but named retirement is disabled Pool-wide.
        let inventory_owns_mirror_predecessor = publication.inventory_retirement_active
            && self.root.replicated_volume.is_none()
            && self.external_mutation_deadline.is_none();
        let protected = protected_data.checked_add(self.volume_write_file_floor()?)
            .ok_or(PoolRuntimeError::Bounds)?;
        if publication.standalone
            && inventory_owns_mirror_predecessor
            && (self.pool.has_single_raw_checkpoint_inventory()
                || self.pool.has_complete_raw_protection_mirror())
        {
            self.refill_standalone_checkpoint_receipts(dependencies, len, protected)?;
        }
        if let SharedIssue::Selected = self.try_select_shared_checkpoint(
            &mut next, len, dependencies, CheckpointBudget::Guarded(protected),
            inventory_owns_mirror_predecessor, before_unscoped,
        )? {
            return self.finish_root_publication(next, len, true);
        }
        before_unscoped();
        if inventory_owns_mirror_predecessor && !publication.standalone
            && self.pool.has_complete_raw_protection_mirror()
        {
            return self.publish_funded_root(next, dependencies, Some(protected), None, true);
        }
        // A mounted mirror can drain before the first grant. Even with
        // no peers, fund the selector on both members before staging.
        if (protected != 0 && self.can_protect_coupled_raw_root())
            || (!publication.standalone && self.pool.has_complete_raw_protection_mirror())
        {
            return self.publish_root_with_required_dependencies(next, dependencies, Some(protected));
        }
        self.stage_immutable_dependencies(dependencies)?;
        self.publish_root(next)
    }

    fn try_publish_mounted_erasure_volume(
        &mut self,
        reference: DatasetRootRef,
        dependencies: &[(ObjectKey, &[u8])],
        other_claims: u64,
        before_unscoped: &mut dyn FnMut(),
    ) -> Result<Option<CanonicalPoolRoot>> {
        let mut next = self.next_dataset_root(reference)?;
        self.check_root_for_selection(&mut next)?;
        let len = self.quote_dataset_root_replacement(&mut next);
        let protected = other_claims.checked_add(self.volume_write_file_floor()?)
            .ok_or(PoolRuntimeError::Bounds)?;
        let preview = self.protect_root_growth(protected, len)?;
        let Some(funded) = self.pool.fund_checkpoint(dependencies, len, CheckpointBudget::Combined(preview))?
            else { return Ok(Some(next)); };
        // An attempted coupled append never retries through the split path.
        before_unscoped();
        let mut started = false;
        let result = funded.select_erasure(&mut started, |frontiers| {
            next.member_next_records = frontiers;
            next.encode_for_selection()
        });
        self.finish_coupled_publication(next, len, started, result)?;
        #[cfg(test)]
        FUNDED_ERASURE_VOLUMES.with(|calls| calls.set(calls.get() + 1));
        Ok(None)
    }

    // Quote the marker, the entire checkpoint and all protected bytes.
    // An uncertain marker fences even if no root moved.
    fn refill_standalone_checkpoint_receipts(
        &mut self,
        dependencies: &[(ObjectKey, &[u8])],
        len: usize,
        protected: u64,
    ) -> Result<()> {
        let mut uncertain = false;
        match self.pool.refill_receipts_for_raw_checkpoint(dependencies, len, protected, &mut uncertain) {
            Err(error) if uncertain => {
                self.pending_payload.fence();
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            result => result.map_err(Into::into),
        }
    }

    fn try_select_shared_checkpoint(
        &mut self,
        next: &mut CanonicalPoolRoot,
        len: usize,
        dependencies: &[(ObjectKey, &[u8])],
        budget: CheckpointBudget,
        inventory_owns_mirror_predecessor: bool,
        before_unscoped: &mut dyn FnMut(),
    ) -> Result<SharedIssue> {
        self.check_root_for_selection(next)?;
        let Some(funded) = self.pool.fund_checkpoint(dependencies, len, budget)?
            else { return Ok(SharedIssue::Unfunded); };
        let mut started = false;
        let result = funded.select_shared(
            inventory_owns_mirror_predecessor, &mut started, before_unscoped,
            |frontiers| {
                next.member_next_records = frontiers;
                next.encode_for_selection()
            },
        );
        match result {
            Err(error) if started => {
                self.pending_payload.fence();
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            Err(error) => Err(error.into()),
            Ok(false) => Ok(SharedIssue::Declined),
            Ok(true) => Ok(SharedIssue::Selected),
        }
    }

    /// Publish caller-staged catalog changes only after the
    /// complete candidate composition validates. Failed publication leaves
    /// the live in-memory composition unchanged.
    pub fn publish_metadata(&mut self) -> Result<()> {
        let RootClosure { next, .. } = self.next_metadata_with_roots_and_reclaim(&[], None, &[])?;
        self.publish_administrative_root(next)?;
        self.pending_metadata = None;
        Ok(())
    }

    /// Publish the staged catalog and the supplied semantic roots as
    /// one canonical composition. All immutable roots are durable before the
    /// single Pool root makes any of them reachable.
    pub fn publish_metadata_with_roots(&mut self, updates: &[DatasetRootUpdate<'_>]) -> Result<()> {
        self.publish_metadata_with_roots_and_reclaim(updates, None, None)
    }

    pub fn publish_metadata_with_roots_and_reclaim(
        &mut self,
        updates: &[DatasetRootUpdate<'_>],
        reclaim: Option<FilesystemReclaimQueueUpdate<'_>>,
        protected_transaction: Option<&[(ObjectKey, Vec<u8>)]>,
    ) -> Result<()> {
        let has_reclaim = reclaim.is_some();
        let plan = self.next_metadata_with_roots_and_reclaim(updates, reclaim, protected_transaction.unwrap_or_default())?;
        if protected_transaction.is_some() && !self.can_protect_coupled_raw_root() {
            return Err(PoolRuntimeError::CorruptRoot("protected filesystem transaction lost its Pool authority"));
        }
        let filesystem = has_reclaim || updates.iter().any(|update| update.kind == DatasetRootKind::Filesystem);
        self.select_metadata_dependencies(plan, reclaim, protected_transaction.is_some(), filesystem)
    }

    fn select_metadata_dependencies(&mut self, plan: RootClosure<'_>,
        reclaim: Option<FilesystemReclaimQueueUpdate<'_>>, protected: bool, filesystem: bool,
    ) -> Result<()> {
        let RootClosure { mut next, entries: encoded_updates } = plan;
        let growing_grant = next.file_reservations.total > self.root.file_reservations.total;
        self.check_root_for_selection(&mut next)?;
        if let Some(queue) = reclaim {
            self.finish_reclaim_queue_omissions(queue, &next, &encoded_updates)?;
        }
        if protected || (growing_grant && self.can_protect_coupled_raw_root()) {
            // Selecting a larger grant costs append space itself. Protect the
            // successor floor alongside the dependencies and selector on each copy.
            let floor = next.file_reservations.total.max(self.root.file_reservations.total);
            let protected = if floor == next.file_reservations.total {
                self.held_independent_file_payload(floor)?
            } else {
                self.held_payload_with_grants(floor)?
            };
            // Both classes share this complete replica roster. Price the
            // whole transaction before staging any immutable dependencies.
            self.publish_root_with_required_dependencies(next, &encoded_updates, Some(protected))?;
        } else {
            self.publish_with_dependencies(
                next,
                &encoded_updates,
                filesystem,
            )?;
        }
        self.pending_metadata = None;
        Ok(())
    }

    /// Try the bounded ordinary filesystem publisher. A false result is a
    /// read-only refusal; errors from the attempted publication never retry.
    pub fn try_publish_combined_filesystem_checkpoint(
        &mut self,
        update: &DatasetRootUpdate<'_>,
        reclaim: Option<FilesystemReclaimQueueUpdate<'_>>,
        transaction: &[(ObjectKey, Vec<u8>)],
    ) -> Result<bool> {
        let Some(plan) = self.plan_combined_filesystem_checkpoint(update, reclaim, transaction, false)?
            else { return Ok(false); };
        self.select_combined_filesystem(plan).map(|unfunded| unfunded.is_none())
    }

    /// Keep the signed candidate for the floor publisher on a clean
    /// capacity refusal. A shared shape refusal still needs the entire
    /// funded transaction, not a split publication with weaker protection.
    fn select_combined_filesystem<'a>(&mut self, mut plan: RootClosure<'a>) -> Result<Option<RootClosure<'a>>> {
        let FileObligations { len, protected, preview } = self.file_obligations(&mut plan)?;
        match self.try_select_shared_checkpoint(&mut plan.next, len, &plan.entries,
            CheckpointBudget::Combined(preview), false, &mut || {})?
        {
            SharedIssue::Unfunded => return Ok(Some(plan)),
            SharedIssue::Selected => self.finish_root_publication(plan.next, len, true)?,
            SharedIssue::Declined => self.publish_root_with_required_dependencies(plan.next, &plan.entries, Some(protected))?,
        }
        Ok(None)
    }

    fn plan_combined_filesystem_checkpoint<'a>(
        &self,
        update: &DatasetRootUpdate<'a>,
        reclaim: Option<FilesystemReclaimQueueUpdate<'a>>,
        transaction: &'a [(ObjectKey, Vec<u8>)],
        native: bool,
    ) -> Result<Option<RootClosure<'a>>> {
        if !self.can_protect_coupled_raw_root() || self.pending_metadata.is_some()
            || (!native && (update.dataset_id != ROOT_DATASET_ID || !self.can_protect_ordinary_root()))
            || update.kind != DatasetRootKind::Filesystem
            || reclaim.as_ref().is_some_and(|queue| queue.dataset_id != update.dataset_id)
            || update.unwritten_bytes != self.filesystem_reserved_bytes(update.dataset_id)
        {
            return Ok(None);
        }
        if !self.can_protect_ordinary_root() {
            // Leave all omission/retry work to the guarded coupled
            // publisher. No partially installed page can be inherited
            // here merely because its immutable name already exists.
            if self.root.replicated_volume.is_some() { return Ok(None); }
            if let Some(queue) = reclaim {
                let index = filesystem_reclaim_index_key(queue.dataset_id, blake3::hash(queue.index).as_bytes());
                let partial = |key| self.pool.raw_mirror_has_unselected_dependency(key, &self.root.member_next_records);
                if partial(index) || queue.pages.iter().any(|(key, _)| {
                    self.pool.raw_mirror_reuse_needs_retirement(*key) || partial(*key)
                }) { return Ok(None); }
            }
        }
        let mut plan = self.next_metadata_with_roots_and_reclaim(std::slice::from_ref(update), reclaim, transaction)?;
        self.check_root_for_selection(&mut plan.next)?;
        Ok(Some(plan))
    }

    fn file_obligations(&self, plan: &mut RootClosure<'_>) -> Result<FileObligations> {
        #[cfg(all(target_os = "linux", test))]
        FILE_OBLIGATIONS.with(|calls| calls.set(calls.get() + 1));
        plan.next.member_next_records = self.pool.raw_member_next_records();
        let len = plan.next.encoded_len();
        let protected = self.held_independent_file_payload(self.root.file_reservations.total)?;
        let preview = self.protect_root_growth(protected, len)?;
        Ok(FileObligations { len, protected, preview })
    }

    /// The signed dependencies and typed successor stay under this one
    /// mutable turn. Only a clean decline can switch physical publishers.
    /// Errors, even on first submission, never run another publisher.
    #[cfg(target_os = "linux")]
    pub fn issue_combined_filesystem_checkpoint(
        &mut self,
        cut: FilesystemCut<'_>,
        update: &DatasetRootUpdate<'_>,
        reclaim: Option<FilesystemReclaimQueueUpdate<'_>>,
        transaction: &[(ObjectKey, Vec<u8>)],
        fallback: FilesystemFallback,
    ) -> Result<FilesystemIssue> {
        use FilesystemIssue::*;
        self.ensure_publishable()?;
        if !self.admit_filesystem_cut(cut)? {
            return Err(PoolRuntimeError::Io {
                operation: "wait for hosted filesystem checkpoint turn",
                path: PathBuf::from("Pool filesystem"),
                source: std::io::ErrorKind::WouldBlock.into(),
            });
        }
        let turn = cut.turn;
        let Some(host) = turn.publication_host() else {
            return Err(self.fence_hosted_publication("lost filesystem publication turn"));
        };
        if cut.post_only() && !self.can_project_filesystem(update.dataset_id) { return Ok(NotApplicable); }
        let Some(mut plan) = self.plan_combined_filesystem_checkpoint(update, reclaim, transaction, true)?
            else { return Ok(NotApplicable); };
        let mut unfunded = false;
        if let Some(source) = self.dataset_root(update.dataset_id) {
            let quote = self.file_obligations(&mut plan)?;
            let successor = plan.next.dataset_roots.get(&update.dataset_id).ok_or(
                PoolRuntimeError::InvalidFilesystem("combined checkpoint lost its filesystem successor"),
            )?;
            let queue = plan.next.filesystem_reclaim_indexes.get(&update.dataset_id).copied();
            let offer = RootOffer {
                closure: plan, len: quote.len, protected: quote.preview, deadline: None,
                contract: RootContract::File { source, table: cut.table() },
            };
            match self.issue_root(turn, offer)? {
                RootIssue::Posted(flight) => return Ok(Posted(PostedFilesystemCheckpoint {
                    flight, source, successor, queue, post_only: cut.post_only(), host: host.clone(),
                })),
                RootIssue::Declined(closure) => plan = closure,
                RootIssue::Unfunded(closure) => { plan = closure; unfunded = true; }
            }
        }
        if turn.publication_host().is_none() {
            return Err(self.fence_hosted_publication("provider lost during checkpoint planning"));
        }
        if cut.post_only() { return Ok(NotApplicable); }
        if !turn.guarded_publication_current() {
            return Err(self.fence_hosted_publication("guarded checkpoint lost its reserved barrier port"));
        }
        self.ensure_publishable()?;
        // No other owner can change dataset state in this interval. A
        // lower decline may nevertheless have observed a different append
        // frontier. Discard its preview, not the signed dependency list.
        match fallback {
            FilesystemFallback::Coupled => {
                if !self.can_protect_coupled_raw_root() {
                    return Err(PoolRuntimeError::CorruptRoot("protected filesystem transaction lost its Pool authority"));
                }
                self.select_metadata_dependencies(plan, reclaim, true, true)?;
            }
            FilesystemFallback::Ordinary => {
                self.ensure_filesystem_fallback(update)?;
                let remaining = if unfunded { Some(plan) } else { self.select_combined_filesystem(plan)? };
                if let Some(plan) = remaining { self.select_filesystem_floor(update, plan)?; }
            }
        }
        Ok(Selected)
    }

    /// Once the host has custody, a lost join is uncertain even if the
    /// runtime has not observed the selecting write. Never repair by retry.
    #[cfg(target_os = "linux")]
    pub fn fence_hosted_publication(&mut self, reason: &'static str) -> PoolRuntimeError {
        self.pending_payload.fence();
        PoolRuntimeError::PublicationOutcomeUncertain(StoreError::InvalidOptions { reason })
    }

    #[cfg(target_os = "linux")]
    pub fn finish_combined_filesystem_checkpoint(&mut self, job: &mut PostedFilesystemCheckpoint) -> Result<bool> {
        if job.flight.installed() {
            return Err(PoolRuntimeError::InvalidFilesystem("hosted filesystem checkpoint already joined"));
        }
        if !self.join_root(&job.host, &mut job.flight, RootDependency::File(&job.source))? {
            return Ok(false);
        }
        if !self.matches_posted_filesystem(job) {
            self.abort_posted_filesystem_checkpoint(job);
            return Err(self.fence_hosted_publication("selected filesystem or reclaim index differs from its posted candidate"));
        }
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    fn matches_posted_filesystem(&self, job: &PostedFilesystemCheckpoint) -> bool {
        self.dataset_root(job.source.dataset_id) == Some(job.successor)
            && self.root.filesystem_reclaim_indexes.get(&job.source.dataset_id).copied() == job.queue
    }

    #[cfg(target_os = "linux")]
    fn owns_posted_checkpoint(&self, job: &PostedFilesystemCheckpoint) -> bool {
        job.flight.installed() && Arc::ptr_eq(&job.flight.owner, &self.pending_payload)
            && !self.publication_requires_reopen() && !job.host.lost()
            && job.flight.epoch == self.pool.placement_epoch()
    }

    #[cfg(target_os = "linux")]
    pub fn abort_posted_filesystem_checkpoint(&mut self, job: &mut PostedFilesystemCheckpoint) {
        self.pending_payload.fence();
        job.flight.abort();
    }

    #[cfg(target_os = "linux")]
    fn current_posted_root(&self, job: &PostedFilesystemCheckpoint) -> bool {
        self.owns_posted_checkpoint(job) && self.publisher.idle()
            && job.flight.generation.checked_add(1) == Some(self.generation())
            && job.successor.kind == DatasetRootKind::Filesystem && self.matches_posted_filesystem(job)
    }

    /// A mirror still verifies both members through its guarded reader.
    /// A posted singleton may not drop a missing pair and read a new one.
    #[cfg(target_os = "linux")]
    pub fn with_posted_filesystem_readback<T, E>(&self, job: &mut PostedFilesystemCheckpoint,
        table: ObjectKey, check: impl FnOnce(Option<[&[u8]; 2]>) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where E: From<PoolRuntimeError> + From<StoreError>
    {
        if !self.current_posted_root(job) {
            job.flight.abort();
            return Err(PoolRuntimeError::InvalidFilesystem("lost selected filesystem readback").into());
        }
        self.pool.with_checkpoint_readback(&mut job.flight.pending, job.successor.object_key,
            job.successor.digest, table, check).inspect_err(|_| job.flight.abort())
    }

    /// The owner has re-read the typed root.
    /// Check the exact selection before the commit tail can service debt.
    #[cfg(target_os = "linux")]
    pub fn begin_posted_filesystem_sync<'a>(
        &mut self, job: &'a mut PostedFilesystemCheckpoint,
    ) -> Result<PostedFilesystemSync<'a>> {
        if !self.current_posted_root(job) || !job.flight.pending.settled() {
            self.abort_posted_filesystem_checkpoint(job);
            return Err(self.fence_hosted_publication("final filesystem sync lost its selected root or readback"));
        }
        let (selected, queue) = (job.successor, job.queue);
        Ok(PostedFilesystemSync { job, selected, queue, generation: self.generation() })
    }

    /// Only the synchronous table service runs between these checks, under
    /// the same owner and checkpoint turn. A queue selection supersedes
    /// the physical witness, never the file's logical durability obligation.
    #[cfg(target_os = "linux")]
    pub fn try_finish_posted_filesystem_sync(&mut self, sync: PostedFilesystemSync<'_>) -> Result<bool> {
        let PostedFilesystemSync { job, selected, queue, generation } = sync;
        let id = selected.dataset_id;
        let queue_changed = self.root.filesystem_reclaim_indexes.get(&id) != queue.as_ref();
        if !self.owns_posted_checkpoint(job) || self.dataset_root(id) != Some(selected)
            || self.generation() < generation || (self.generation() != generation) != queue_changed
        {
            return Err(self.fence_hosted_publication("filesystem changed during checkpoint service"));
        }
        if queue_changed {
            if job.post_only {
                return Err(self.fence_hosted_publication("projected sync changed its reclaim index after selection"));
            }
            // Never use the earlier file-only shortcut after a queue commit.
            self.finish_local_carrier_sync().map_err(PoolRuntimeError::PublicationOutcomeUncertain)?;
            if !self.owns_posted_checkpoint(job) {
                return Err(self.fence_hosted_publication("lost owner during reclaim barrier"));
            }
            return Ok(true);
        }
        if self.external_mutation_deadline.is_some() || self.pending_metadata.is_some() { return Ok(false); }
        self.pool.try_reuse_hosted_full_sync(&mut job.flight.pending).map_err(|error| {
            self.pending_payload.fence();
            PoolRuntimeError::PublicationOutcomeUncertain(error)
        })
    }

    /// If combined publication declined before staging, price the fallback
    /// as one append. Without held Data credit, an exact metadata closure
    /// can use the commit reserve; it cannot stage just its dependencies.
    pub fn publish_filesystem_checkpoint_fallback(
        &mut self,
        update: &DatasetRootUpdate<'_>,
        reclaim: Option<FilesystemReclaimQueueUpdate<'_>>,
        transaction: &[(ObjectKey, Vec<u8>)],
    ) -> Result<()> {
        self.ensure_filesystem_fallback(update)?;
        let plan = self.next_metadata_with_roots_and_reclaim(std::slice::from_ref(update), reclaim, transaction)?;
        self.select_filesystem_floor(update, plan)
    }

    fn ensure_filesystem_fallback(&self, update: &DatasetRootUpdate<'_>) -> Result<()> {
        if !self.can_protect_ordinary_root()
            || update.dataset_id != ROOT_DATASET_ID || update.kind != DatasetRootKind::Filesystem
        {
            return Err(PoolRuntimeError::CorruptRoot("filesystem fallback lost its singleton authority"));
        }
        Ok(())
    }

    fn select_filesystem_floor(&mut self, update: &DatasetRootUpdate<'_>, plan: RootClosure<'_>) -> Result<()> {
        self.ensure_filesystem_fallback(update)?;
        let RootClosure { mut next, entries } = plan;
        let floor = next.file_reservations.total.max(self.root.file_reservations.total);
        let protected = if floor == next.file_reservations.total {
            self.held_independent_file_payload(floor)?
        } else {
            self.held_payload_with_grants(floor)?
        };
        self.check_root_for_selection(&mut next)?;
        if protected == 0 && self.pending_metadata.is_none()
            && self.root.replicated_volume.is_none()
            && entries.len() < 128 && self.pool.raw_data_append_credit()? == Some(0)
        {
            // Do not wait until the selecting append fails: several metadata
            // checkpoints can use the reserve after Data runs out, leaving
            // no window for a later inventory move. Carry the selected
            // inventory, omitting no semantic objects. This size is only a
            // search demand; the coupled publisher below still prices the
            // exact closure and the actual frontier before staging.
            next.member_next_records = self.pool.raw_member_next_records();
            let mut demand = self.pool.data_object_append_cost(next.encoded_len() as u64)?;
            for (_, bytes) in &entries {
                demand = demand.checked_add(self.pool.data_object_append_cost(bytes.len() as u64)?)
                    .ok_or(StoreError::NoSpace)?;
            }
            if demand <= 256 * 1024 {
                if let Err(error) = self.pool.make_raw_grant_append_room(demand) {
                    return Err(if self.publication_requires_reopen() {
                        PoolRuntimeError::PublicationOutcomeUncertain(error)
                    } else {
                        error.into()
                    });
                }
            }
        }
        if next.file_reservations.total < self.root.file_reservations.total
            && self.may_drain_mounted_volume()
        {
            next.member_next_records = self.pool.raw_member_next_records();
            let len = next.encoded_len();
            if let Some(work) = self.pool.raw_singleton_checkpoint_carry_cost(&entries, len)? {
                let frozen = self.protect_root_growth(protected, len)?;
                let selecting = frozen.checked_add(work).ok_or(StoreError::NoSpace)?;
                if self.pool.raw_data_append_credit()?.is_some_and(|room| room < selecting) {
                    let workspace = self.pool.file_conversion_workspace(floor);
                    // The carry still selects the predecessor. It must keep
                    // both its conversion workspace and the full selecting
                    // charge (the two cuts are consecutive, not additive).
                    let demand = frozen.checked_add(work.max(workspace)).ok_or(StoreError::NoSpace)?;
                    self.carry_for_filesystem_conversion(demand)?;
                }
            }
        }
        self.publish_root_with_required_dependencies(
            next, &entries, (protected != 0).then_some(protected),
        )?;
        self.pending_metadata = None;
        Ok(())
    }

    fn carry_for_filesystem_conversion(&mut self, demand: u64) -> Result<()> {
        let result = (|| {
            if !volume_retirement::checkpoint_for_volume_claim(self, demand, false)? {
                self.pool.make_raw_grant_append_room(demand)?;
            }
            Ok(())
        })();
        match result {
            Err(PoolRuntimeError::Store(error)) if self.publication_requires_reopen() => {
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            result => result,
        }
    }

    fn next_metadata_with_roots_and_reclaim<'a>(
        &self,
        updates: &[DatasetRootUpdate<'a>],
        reclaim: Option<FilesystemReclaimQueueUpdate<'a>>,
        transaction: &'a [(ObjectKey, Vec<u8>)],
    ) -> Result<RootClosure<'a>> {
        #[cfg(all(target_os = "linux", test))]
        ROOT_CANDIDATES.with(|calls| calls.set(calls.get() + 1));
        self.ensure_publishable()?;
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        if let Some(candidate) = &self.pending_metadata {
            candidate.catalog.check_property_changes_from(&self.root.catalog)?;
            next.catalog = RootCatalog::new(candidate.catalog.clone());
        }
        let catalog = next.catalog.checked()?;
        if self.pending_metadata.is_some() {
            // Bulk catalog staging is used for snapshot reconciliation;
            // removing a live dataset must run its lifecycle/release path.
            let mut rows = catalog.0.iter().peekable();
            let mut live_removed = false;
            next.dataset_roots.retain(|id, row| {
                while rows.peek().is_some_and(|(key, _)| key < id) { rows.next(); }
                let kept = rows.next_if(|(key, _)| key == id).is_some();
                live_removed |= !kept && row.kind != DatasetRootKind::Snapshot;
                kept
            });
            if live_removed {
                return Err(PoolRuntimeError::CorruptRoot("staged catalog cannot remove a live dataset"));
            }
        }
        let queue_rows = reclaim.as_ref().map_or(0, |queue| queue.pages.len() + 1);
        let mut encoded_updates = Vec::with_capacity(updates.len() + queue_rows + transaction.len());
        let mut updated_ids = BTreeSet::new();
        for update in updates {
            if updates.len() > 1 && !updated_ids.insert(update.dataset_id) {
                return Err(PoolRuntimeError::CorruptRoot("duplicate dataset root in metadata transaction"));
            }
            catalog.validate_kind(update.dataset_id, update.kind)?;
            if update.kind != DatasetRootKind::Filesystem && update.unwritten_bytes != 0 {
                return Err(PoolRuntimeError::CorruptRoot(
                    "non-filesystem holds a file reservation",
                ));
            }
            next.file_reservations.set(update.dataset_id, update.unwritten_bytes)?;
            let reference = make_dataset_root_ref(
                update.dataset_id,
                update.kind,
                update.semantic_generation,
                update.bytes,
            );
            encoded_updates.push((reference.object_key, update.bytes));
            next.dataset_roots.insert(update.dataset_id, reference);
        }
        // A catalog-only edit cannot drop a filesystem. Removed snapshots
        // never own a file reservation or reclaim index, so no side rows
        // need to be scanned or pruned here.
        let floor = next.file_reservations.total;
        if floor > self.root.file_reservations.total {
            // Do not install a new promise over a previously admitted writer.
            self.ensure_physical_capacity(self.independent_file_grant_floor(floor)?)?;
        }
        if let Some(update) = reclaim {
            append_reclaim_update(&mut next, update, &mut encoded_updates)?;
        }
        encoded_updates.extend(transaction.iter().map(|(key, bytes)| (*key, bytes.as_slice())));
        Ok(RootClosure { next, entries: encoded_updates })
    }

    /// Publish only filesystem maintenance state, without selecting staged
    /// catalog edits or advancing the filesystem's semantic generation.
    pub fn publish_filesystem_reclaim_queue(
        &mut self,
        update: FilesystemReclaimQueueUpdate<'_>,
    ) -> Result<()> {
        self.ensure_publishable()?;
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        let mut entries = Vec::with_capacity(update.pages.len() + 1);
        append_reclaim_update(&mut next, update, &mut entries)?;
        self.check_root_for_selection(&mut next)?;
        self.finish_reclaim_queue_omissions(update, &next, &entries)?;
        if self.can_protect_coupled_raw_root() {
            let held = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
            self.publish_root_with_required_dependencies(next, &entries, Some(held))
        } else {
            self.publish_with_dependencies(next, &entries, true)
        }
    }

    fn finish_reclaim_queue_omissions(
        &mut self,
        update: FilesystemReclaimQueueUpdate<'_>,
        next: &CanonicalPoolRoot,
        retry: &[(ObjectKey, &[u8])],
    ) -> Result<()> {
        if self.external_mutation_deadline.is_some() || self.root.replicated_volume.is_some()
            || !self.pool.has_complete_raw_protection_mirror()
        {
            return Ok(());
        }
        let select = |key| self.pool.raw_mirror_reuse_needs_retirement(key)
            || self.pool.raw_mirror_has_unselected_dependency(key, &self.root.member_next_records);
        let mut candidates: Vec<_> = update.pages.iter().filter(|(key, _)| select(*key)).take(65).collect();
        let index_key = filesystem_reclaim_index_key(update.dataset_id, blake3::hash(update.index).as_bytes());
        let index_partial = self.pool.raw_mirror_has_unselected_dependency(index_key, &self.root.member_next_records);
        if candidates.is_empty() && !index_partial { return Ok(()); }
        if candidates.len() + usize::from(index_partial) > 64 { return Err(StoreError::NoSpace.into()); }
        candidates.sort_unstable_by_key(|(key, _)| *key);
        let mut named = vec![false; candidates.len()];
        for (_, digest) in filesystem_reclaim_index::rows(update.index)? {
            let key = filesystem_reclaim_index::page_key(update.dataset_id, digest);
            if let Ok(index) = candidates.binary_search_by_key(&key, |(key, _)| *key) {
                named[index] = true;
            }
        }
        let invalid = || PoolRuntimeError::CorruptRoot("reclaim page omitted from its exact update");
        if named.contains(&false) || candidates.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(invalid());
        }
        for (key, bytes) in &candidates {
            if filesystem_reclaim_index::page_key(update.dataset_id, blake3::hash(bytes).as_bytes()) != *key {
                return Err(invalid());
            }
        }
        let mut old = Vec::new();
        let mut abandon = Vec::new();
        for (key, bytes) in candidates {
            let pair = (*key, bytes.as_slice());
            if self.pool.raw_mirror_has_unselected_dependency(*key, &self.root.member_next_records) {
                abandon.push(pair);
            } else {
                old.push(pair);
            }
        }
        if index_partial { abandon.push((index_key, update.index)); }
        let all: Vec<_> = old.iter().chain(&abandon).copied().collect();
        volume_retirement::verify_omissions_unreachable(self, &all)?;
        let floor = next.file_reservations.total.max(self.root.file_reservations.total);
        let held = if next.file_reservations.total == self.root.file_reservations.total {
            self.held_reclaim_payload_bytes(floor)?
        } else {
            self.held_payload_with_grants(floor)?
        };
        let digest = self.selected_canonical_predecessor_digest()?;
        let result = (|| {
            self.pool.finish_raw_mirror_omissions(digest, &old, held)?;
            if !abandon.is_empty() {
                let len = next.encoded_len_with_frontiers(self.pool.raw_member_next_records().len());
                let held = self.protect_root_growth(held, len)?;
                self.pool.abandon_raw_mirror_dependency_prepares(digest, &self.root.member_next_records,
                    &abandon, retry, len, held)?;
            }
            Ok(())
        })();
        match result {
            Err(PoolRuntimeError::Store(error)) if self.publication_requires_reopen() => Err(PoolRuntimeError::PublicationOutcomeUncertain(error)),
            result => result,
        }
    }

    /// Complete one exact plain-object retirement set and select the queue
    /// produced by dropping just those entries. This never updates the
    /// filesystem semantic root or stages catalog edits.
    pub fn try_retire_filesystem_queue_batch(
        &mut self,
        keys: &[ObjectKey],
        update: FilesystemReclaimQueueUpdate<'_>,
        permits_payload: impl FnMut(&[u8]) -> bool,
    ) -> Result<bool> {
        if !self.can_protect_ordinary_root() || self.pending_metadata.is_some()
            || update.dataset_id != ROOT_DATASET_ID
        {
            return Ok(false);
        }
        self.ensure_publishable()?;
        let protected = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
        let mut next = self.root.clone();
        next.generation = next_generation(next.generation)?;
        let mut entries = Vec::with_capacity(update.pages.len() + 1);
        append_reclaim_update(&mut next, update, &mut entries)?;
        self.check_root_for_selection(&mut next)?;
        next.member_next_records = self.pool.raw_member_next_records();
        let len = next.encoded_len();
        let preview = self.protect_root_growth(protected, len)?;
        if !self.pool.try_retire_before_checkpoint(keys, permits_payload, &entries, len, preview)? {
            return Ok(false);
        }
        // A failure here leaves the old selected queue replayable, even if
        // the member retirement is already durable. Never try a second path.
        if let Err(error) = self.publish_root_with_required_dependencies(next, &entries, Some(protected)) {
            self.pending_payload.fence();
            return Err(error);
        }
        Ok(true)
    }

    /// Reference from the selected root, without a member read.
    pub fn filesystem_reclaim_index_reference(&self, id: DatasetId) -> Option<(ObjectKey, [u8; 32])> {
        let &digest = self.root.filesystem_reclaim_indexes.get(&id)?;
        Some((filesystem_reclaim_index_key(id, &digest), digest))
    }

    pub fn filesystem_reclaim_index(&self, id: DatasetId) -> Result<Option<Vec<u8>>> {
        let Some((key, digest)) = self.filesystem_reclaim_index_reference(id) else {
            return Ok(None);
        };
        let (bytes, receipt) = self.pool.get_with_current_receipt(DeviceIoClass::Data, key)?
            .ok_or(PoolRuntimeError::CorruptRoot("selected filesystem reclaim index is missing"))?;
        if receipt.payload_digest != digest {
            return Err(PoolRuntimeError::CorruptRoot("selected filesystem reclaim index digest differs"));
        }
        Ok(Some(bytes))
    }

    fn publish_with_dependencies(
        &mut self,
        mut next: CanonicalPoolRoot,
        entries: &[(ObjectKey, &[u8])],
        raw_publication: bool,
    ) -> Result<()> {
        self.check_root_for_selection(&mut next)?;
        if raw_publication && !self.pool.raw_member_next_records().is_empty() {
            self.publish_root_with_required_dependencies(next, entries, None)
        } else {
            self.stage_immutable_dependencies(entries)?;
            self.publish_root(next)
        }
    }

    fn apply_parity_worker_policy(&mut self) {
        use tidefs_dataset_properties::{
            PropertyKey, PropertyValue, DEFAULT_PARITY_WORKERS, PARITY_WORKERS_PROPERTY,
        };
        let key = PropertyKey::new(PARITY_WORKERS_PROPERTY);
        let cap = match self.root.pool_properties.value.get(&key).map(|entry| &entry.value) {
            Some(PropertyValue::U64(value)) => *value,
            None => u64::from(DEFAULT_PARITY_WORKERS),
            _ => 0,
        };
        self.pool.set_parity_worker_pool_cap(cap);
    }

    /// Atomically create a catalog entry and its initial typed semantic root.
    #[allow(clippy::too_many_arguments)]
    pub fn create_dataset_with_root(
        &mut self,
        path: &str,
        id: DatasetId,
        dataset_type: DatasetType,
        properties: Vec<u8>,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
        semantic_generation: u64,
        semantic_root: &[u8],
    ) -> Result<DatasetRootRef> {
        let properties = DatasetCreateProperties::check(properties)?;
        self.create_dataset_with_initial_metadata(
            path, id, dataset_type, properties, flags, sync_guarantee,
            semantic_generation, semantic_root, &[],
        )
    }

    /// Publish an initial transaction and its typed root with the new catalog
    /// entry. The filesystem supplies exact immutable keyed metadata, not
    /// placement or admission policy.
    #[allow(clippy::too_many_arguments)]
    pub fn create_dataset_with_initial_metadata(
        &mut self,
        path: &str,
        id: DatasetId,
        dataset_type: DatasetType,
        properties: DatasetCreateProperties,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
        semantic_generation: u64,
        semantic_root: &[u8],
        metadata: &[(ObjectKey, Vec<u8>)],
    ) -> Result<DatasetRootRef> {
        self.ensure_publishable()?;
        let (mut next, reference) = self.plan_dataset_create(
            path, id, dataset_type, properties, flags, sync_guarantee,
            semantic_generation, semantic_root,
        )?;
        self.check_root_for_selection(&mut next)?;

        let protected = if !self.is_unpublished()
            && (dataset_type == DatasetType::Volume || !metadata.is_empty())
        {
            self.protected_coupled_raw_root_bytes()?
        } else {
            None
        };
        if let Some(protected) = protected {
            // The qualified roster shares Metadata and Data placement, so one
            // plan can include initial metadata, the semantic root and selector.
            let entries = metadata.iter().map(|(key, bytes)| (*key, bytes.as_slice()))
                .chain(std::iter::once((reference.object_key, semantic_root)))
                .collect::<Vec<_>>();
            self.publish_root_with_required_dependencies(next, &entries, Some(protected))?;
        } else {
            // Bootstrap, separate class placement, and external leases keep
            // their existing ordered publication path.
            if !metadata.is_empty() {
                self.pool.put_prepublication_metadata_batch(metadata)?;
            }
            self.stage_immutable_dependencies(&[(reference.object_key, semantic_root)])?;
            self.publish_root(next)?;
        }
        Ok(reference)
    }

    /// Validate the provisional initial filesystem before an exported history
    /// turn. The caller stages and authenticates metadata without writing;
    /// the provisional root and ID are never published by this check.
    #[allow(clippy::too_many_arguments)]
    pub fn check_named_filesystem_creation(
        &self,
        path: &str,
        id: DatasetId,
        properties: DatasetCreateProperties,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
        semantic_generation: u64,
        semantic_root: &[u8],
    ) -> Result<()> {
        self.ensure_publishable()?;
        let (next, _) = self.plan_dataset_create(
            path, id, DatasetType::Filesystem, properties, flags, sync_guarantee,
            semantic_generation, semantic_root,
        )?;
        self.validate_root_candidate(&next)
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_dataset_create(
        &self,
        path: &str,
        id: DatasetId,
        dataset_type: DatasetType,
        properties: DatasetCreateProperties,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
        semantic_generation: u64,
        semantic_root: &[u8],
    ) -> Result<(CanonicalPoolRoot, DatasetRootRef)> {
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before dataset creation",
            ));
        }
        if dataset_type != DatasetType::Snapshot {
            self.root.catalog.check_creation_parent(path)?;
        }
        let kind = DatasetRootKind::from_dataset_type(dataset_type);
        let reference = make_dataset_root_ref(id, kind, semantic_generation, semantic_root);
        let mut next = self.root.clone();
        next.catalog.edit().create(
            path,
            id,
            dataset_type,
            next_generation(next.generation)?,
            properties.0,
            flags,
            sync_guarantee,
        )?;
        next.dataset_roots.insert(id, reference);
        next.generation = next_generation(next.generation)?;

        Ok((next, reference))
    }

    /// Create a sparse volume under the exclusive exported Pool claim after
    /// recovering the same filesystem parent admitted by the read-only owner.
    pub fn create_admitted_volume(
        &mut self,
        path: &str,
        admitted_parent: Option<DatasetId>,
        capacity_bytes: u64,
        properties: Vec<u8>,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
    ) -> Result<(DatasetId, VolumeGeometry)> {
        self.ensure_publishable()?;
        self.require_volume_create_parent(path, admitted_parent)?;
        if self.exported_named_history_overflow() {
            // Validate the request before changing inventory. The provisional
            // ID and candidate below are never published or retained.
            let root = VolumeRoot::empty(capacity_bytes)?;
            let (next, _) = self.plan_dataset_create(
                path, self.next_named_dataset_id()?, DatasetType::Volume,
                DatasetCreateProperties::check(properties.clone())?, flags, sync_guarantee,
                root.generation, &encode_volume_root(&root),
            )?;
            self.validate_root_candidate(&next)?;
            self.checkpoint_exported_named_history()?;
            self.require_volume_create_parent(path, admitted_parent)?;
        }
        let id = self.next_named_dataset_id()?;
        let geometry = self.create_volume(path, id, capacity_bytes, properties, flags, sync_guarantee)?;
        Ok((id, geometry))
    }

    fn require_volume_create_parent(&self, path: &str, admitted: Option<DatasetId>) -> Result<()> {
        if self.root.catalog.check_creation_parent(path)? != admitted {
            return Err(PoolRuntimeError::InvalidVolume(
                "create parent identity changed during writable recovery",
            ));
        }
        Ok(())
    }

    /// Atomically create a cataloged named volume and its empty sparse root.
    pub fn create_volume(
        &mut self,
        path: &str,
        id: DatasetId,
        capacity_bytes: u64,
        properties: Vec<u8>,
        flags: DatasetFlags,
        sync_guarantee: SyncGuarantee,
    ) -> Result<VolumeGeometry> {
        let volume_root = VolumeRoot::empty(capacity_bytes)?;
        let properties = DatasetCreateProperties::check(properties)?;
        self.create_dataset_with_initial_metadata(
            path,
            id,
            DatasetType::Volume,
            properties,
            flags,
            sync_guarantee,
            volume_root.generation,
            &encode_volume_root(&volume_root),
            &[],
        )?;
        Ok(volume_root.geometry)
    }

    /// Atomically rename one cataloged dataset and every direct snapshot path.
    /// Stable dataset identities and typed semantic roots remain unchanged.
    pub fn rename_dataset(&mut self, old_path: &str, new_path: &str) -> Result<DatasetId> {
        self.rename_checked_dataset(old_path, new_path, None)
    }

    /// Replan a mounted rename against the current catalog after a history turn.
    pub fn rename_checked_dataset(
        &mut self, old_path: &str, new_path: &str, admitted: Option<DatasetRenameAdmission>,
    ) -> Result<DatasetId> {
        self.ensure_publishable()?;
        let (next, identities) = self.plan_dataset_rename(old_path, new_path)?;
        if let Some(admitted) = admitted {
            admitted.require_exact(identities)?;
        }
        self.publish_administrative_root(next)?;
        Ok(identities.source)
    }

    /// Check the full candidate catalog without publishing it.
    pub fn check_dataset_rename(&self, old_path: &str, new_path: &str) -> Result<DatasetRenameAdmission> {
        let (next, admission) = self.plan_dataset_rename(old_path, new_path)?;
        self.validate_root_candidate(&next)?;
        Ok(admission)
    }

    /// Rename after read-only admission under a fixed-roster exported claim.
    pub fn rename_admitted_dataset(
        &mut self,
        old_path: &str,
        new_path: &str,
        admitted: DatasetRenameAdmission,
    ) -> Result<DatasetId> {
        self.ensure_publishable()?;
        let (mut next, current) = self.plan_dataset_rename(old_path, new_path)?;
        admitted.require_exact(current)?;
        if self.root.catalog.dataset_type(old_path)? == DatasetType::Volume
            && self.exported_named_history_overflow()
        {
            self.validate_root_candidate(&next)?;
            drop(next);
            self.checkpoint_exported_named_history()?;
            let (settled, current) = self.plan_dataset_rename(old_path, new_path)?;
            admitted.require_exact(current)?;
            next = settled;
        }
        self.publish_administrative_root(next)?;
        Ok(admitted.source)
    }

    fn plan_dataset_rename(
        &self,
        old_path: &str,
        new_path: &str,
    ) -> Result<(CanonicalPoolRoot, DatasetRenameAdmission)> {
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before dataset rename",
            ));
        }
        let source = self.root.catalog.lookup(old_path)?;
        self.ensure_volume_export_lineage_inactive(old_path, "renaming its dataset or an ancestor")?;
        let mut next = self.root.clone();
        let parent = next.catalog.edit().rename(old_path, new_path)?;
        next.generation = next_generation(next.generation)?;
        Ok((next, DatasetRenameAdmission { source, parent }))
    }

    /// Validate the requested capacity and any mapped shrink tail without
    /// publishing anything. The writer checks again after recovery.
    pub fn check_volume_resize(&self, path: &str, capacity_bytes: u64) -> Result<()> {
        self.volume_resize_target(path, capacity_bytes).map(|_| ())
    }

    fn volume_resize_target(&self, path: &str, capacity_bytes: u64) -> Result<(VolumeGeometry, PoolVolume)> {
        let geometry = VolumeGeometry::new(capacity_bytes)?;
        let volume = self.open_volume(path)?;
        self.ensure_volume_not_exported(volume.dataset_id, "resizing the volume")?;
        if volume_read_only_from_catalog(&self.root.catalog, path)? {
            return Err(PoolRuntimeError::InvalidVolume("volume is read-only"));
        }
        if geometry.capacity_bytes == volume.root.geometry.capacity_bytes {
            return Err(PoolRuntimeError::InvalidVolume(
                "requested capacity already matches committed capacity",
            ));
        }
        self.require_local_volume_root_change(volume.dataset_id)?;
        if capacity_bytes < volume.root.geometry.capacity_bytes {
            check_volume_shrink_tail(&self.pool, &volume.root, capacity_bytes)?;
        } else {
            // Growth retains the old map even if it wraps it in a new level.
            verify_volume_map_root(&self.pool, &volume.root)?;
        }
        Ok((geometry, volume))
    }

    fn require_local_volume_root_change(&self, dataset_id: DatasetId) -> Result<()> {
        if self
            .root
            .replicated_volume
            .is_some_and(|binding| binding.dataset == dataset_id)
        {
            return Err(PoolRuntimeError::InvalidVolume(
                "replicated volume requires the voter quorum",
            ));
        }
        Ok(())
    }

    /// Commit new exact geometry for one named volume.
    ///
    /// Shrink only an unexported volume whose removed range has no mappings.
    /// A later grow exposes sparse zeroes without changing retained bytes.
    pub fn resize_volume(&mut self, path: &str, capacity_bytes: u64) -> Result<VolumeResizeResult> {
        self.ensure_publishable()?;
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume resize",
            ));
        }
        let (geometry, volume) = self.volume_resize_target(path, capacity_bytes)?;

        let generation = next_generation(volume.root.generation)?;
        let resize_generation = next_generation(volume.root.resize_generation)?;
        let mut objects = Vec::new();
        let map_root = prepare_volume_map_depth(
            &self.pool,
            volume.dataset_id,
            volume.root.map_root,
            volume.root.geometry.map_level(),
            geometry.map_level(),
            &mut objects,
        )?;

        let next_root = VolumeRoot {
            geometry,
            generation,
            resize_generation,
            snapshot_generation: volume.root.snapshot_generation,
            map_root,
        };
        let bytes = encode_volume_root(&next_root);
        let reference = make_dataset_root_ref(
            volume.dataset_id,
            DatasetRootKind::Volume,
            generation,
            &bytes,
        );
        let mut next = self.next_dataset_root(reference)?;
        self.check_root_for_selection(&mut next)?;
        if let Some(protected) = self.protected_coupled_raw_root_bytes()? {
            let mut entries: Vec<_> = objects
                .iter()
                .map(|(key, bytes)| (*key, bytes.as_slice()))
                .collect();
            entries.push((reference.object_key, &bytes));
            self.publish_root_with_required_dependencies(next, &entries, Some(protected))?;
        } else {
            append_volume_dependencies(&mut self.pool, &objects)?;
            self.stage_immutable_dependencies(&[(reference.object_key, &bytes)])?;
            self.publish_root(next)?;
        }
        Ok(VolumeResizeResult {
            geometry,
            generation,
            resize_generation,
        })
    }

    /// Atomically capture one committed volume root as a read-only snapshot.
    ///
    /// The exact current volume-root reference is embedded in the snapshot
    /// root. Both immutable roots become durable before one canonical Pool
    /// root publishes the snapshot catalog entry and the source volume's
    /// monotonic snapshot-generation successor.
    pub fn create_volume_snapshot(&mut self, path: &str) -> Result<VolumeSnapshotSummary> {
        self.create_volume_snapshot_inner(path, None)
    }

    /// Capture the current root of the volume admitted before writable recovery.
    /// The caller holds the exported Pool claim and has activated its labels.
    pub fn create_admitted_volume_snapshot(
        &mut self,
        path: &str,
        admitted_source: DatasetId,
    ) -> Result<VolumeSnapshotSummary> {
        // Validate the recovered source before any retirement writes. The
        // selecting publication then plans again against the new inventory.
        self.ensure_publishable()?;
        self.plan_volume_snapshot_create(path, Some(admitted_source))?;
        self.checkpoint_exported_named_history()?;
        self.create_volume_snapshot_inner(path, Some(admitted_source))
    }

    fn create_volume_snapshot_inner(
        &mut self,
        path: &str,
        admitted_source: Option<DatasetId>,
    ) -> Result<VolumeSnapshotSummary> {
        self.ensure_publishable()?;
        let VolumeSnapshotCreatePlan { mut next, snapshot, source, summary } =
            self.plan_volume_snapshot_create(path, admitted_source)?;
        self.check_root_for_selection(&mut next)?;
        let (snapshot_key, snapshot_bytes) = snapshot;
        let (volume_key, volume_bytes) = source;
        if let Some(protected) = self.protected_coupled_raw_root_bytes()? {
            let entries = [
                (snapshot_key, snapshot_bytes.as_slice()),
                (volume_key, volume_bytes.as_slice()),
            ];
            self.publish_root_with_required_dependencies(next, &entries, Some(protected))?;
        } else {
            self.pool.put(
                DeviceIoClass::Data,
                snapshot_key,
                &snapshot_bytes,
            )?;
            self.pool.put(
                DeviceIoClass::Data,
                volume_key,
                &volume_bytes,
            )?;
            self.pool.sync_all()?;
            self.publish_root(next)?;
        }

        Ok(summary)
    }

    /// Check snapshot creation without writing and return the selected source ID.
    pub fn check_volume_snapshot_create(&self, path: &str) -> Result<DatasetId> {
        self.plan_volume_snapshot_create(path, None)
            .map(|plan| plan.summary.source_dataset_id)
    }

    fn plan_volume_snapshot_create(
        &self,
        path: &str,
        admitted_source: Option<DatasetId>,
    ) -> Result<VolumeSnapshotCreatePlan> {
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume snapshot creation",
            ));
        }
        let source_path = volume_snapshot_source_path(path)?;
        let volume = self.open_volume(source_path)?;
        if admitted_source.is_some_and(|id| id != volume.dataset_id) {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source changed identity during writable recovery",
            ));
        }
        self.ensure_volume_not_exported(volume.dataset_id, "creating a volume snapshot")?;
        if volume_read_only_from_catalog(&self.root.catalog, source_path)? {
            return Err(PoolRuntimeError::InvalidVolume("volume is read-only"));
        }
        if self.root.catalog.contains(path) {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot target already exists",
            ));
        }
        verify_volume_map_root(&self.pool, &volume.root)?;
        // A fresh catalog publication owns this snapshot identity, not the
        // source and pathname that an earlier snapshot might have used.
        let snapshot_id = self.next_named_dataset_id()?;

        let snapshot_generation = next_generation(volume.root.snapshot_generation)?;
        let volume_generation = next_generation(volume.root.generation)?;
        let snapshot_root = SnapshotRoot {
            snapshot_generation,
            source_reference: volume.committed_reference,
        };
        let next_volume_root = VolumeRoot {
            generation: volume_generation,
            snapshot_generation,
            ..volume.root.clone()
        };
        let snapshot_bytes = snapshot_root.encode();
        let volume_bytes = encode_volume_root(&next_volume_root);
        let snapshot_reference = make_dataset_root_ref(
            snapshot_id,
            DatasetRootKind::Snapshot,
            snapshot_generation,
            &snapshot_bytes,
        );
        let volume_reference = make_dataset_root_ref(
            volume.dataset_id,
            DatasetRootKind::Volume,
            volume_generation,
            &volume_bytes,
        );

        let mut next = self.root.clone();
        let pool_generation = next_generation(next.generation)?;
        next.catalog.edit().create(
            path,
            snapshot_id,
            DatasetType::Snapshot,
            pool_generation,
            Vec::new(),
            DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS),
            self.root.catalog.sync_guarantee(source_path)?,
        )?;
        next.catalog.edit().set_lineage_parent(path, volume.dataset_id)?;
        next.catalog.edit().publish_root(path)?;
        next.dataset_roots.insert(snapshot_id, snapshot_reference);
        next.dataset_roots
            .insert(volume.dataset_id, volume_reference);
        next.generation = pool_generation;

        // A local snapshot advances the source volume root without moving
        // the voter history. Refuse an enrolled source before staging either root.
        self.validate_root_candidate(&next)?;
        Ok(VolumeSnapshotCreatePlan {
            next,
            snapshot: (snapshot_reference.object_key, snapshot_bytes),
            source: (volume_reference.object_key, volume_bytes),
            summary: volume_snapshot_summary(path, snapshot_id, source_path, &snapshot_root, &volume.root),
        })
    }

    /// Inspect one named committed volume snapshot and its captured geometry.
    pub fn volume_snapshot_summary_at(&self, path: &str) -> Result<VolumeSnapshotSummary> {
        let id = self.root.catalog.snapshot_lookup(path)?;
        let root = self.load_snapshot_root(id)?;
        let reference = self.root.dataset_roots.get(&id).ok_or(PoolRuntimeError::MissingRoot(id))?;
        let (source, volume) = self.validate_volume_snapshot(path, reference, &root)?;
        Ok(volume_snapshot_summary(path, id, &source, &root, &volume))
    }

    /// List checksum-validated Pool volume snapshots in catalog order.
    ///
    /// Filesystem snapshot roots use their existing filesystem encoding and
    /// are deliberately left to that engine during this migration slice.
    pub fn list_volume_snapshots(&self) -> Result<Vec<VolumeSnapshotSummary>> {
        let mut snapshots = Vec::new();
        for (path, snapshot_id, dataset_type, _, flags, _) in self.root.catalog.list_all() {
            if dataset_type != DatasetType::Snapshot {
                continue;
            }
            if !flags.contains(DatasetFlags::READONLY) || !flags.contains(DatasetFlags::CHECKSUMS) {
                continue;
            }
            let reference = self
                .root
                .dataset_roots
                .get(&snapshot_id)
                .ok_or(PoolRuntimeError::MissingRoot(snapshot_id))?;
            let snapshot_root = self.load_snapshot_root(snapshot_id)?;
            if snapshot_root.source_reference.kind != DatasetRootKind::Volume {
                continue;
            }
            let (source_path, source_root) =
                self.validate_volume_snapshot(&path, reference, &snapshot_root)?;
            snapshots.push(volume_snapshot_summary(
                &path,
                snapshot_id,
                &source_path,
                &snapshot_root,
                &source_root,
            ));
        }
        Ok(snapshots)
    }

    /// Restore a volume from its exact captured root while retaining the
    /// snapshot as an independently reachable read-only object.
    pub fn restore_volume_snapshot(&mut self, path: &str) -> Result<VolumeSnapshotRestoreResult> {
        let mut check = self.begin_live_volume_rollback(path)?;
        while !check.step(self)? {}
        self.select_live_volume_rollback(path, check)
    }

    /// Restore under exclusive offline import custody. Unlike a serving
    /// owner, this caller can spend one bounded turn on inventory retirement.
    pub fn restore_offline_volume_snapshot(
        &mut self,
        path: &str,
    ) -> Result<VolumeSnapshotRestoreResult> {
        self.ensure_volume_rollback_publishable()?;
        let roots = self.volume_snapshot_rollback_roots(path)?;
        self.verify_volume_rollback_roots(&roots)?;
        self.select_volume_rollback(path, roots, true)
    }

    /// Verify the entire retained volume without opening the Pool writable.
    pub fn check_volume_snapshot_rollback(&self, path: &str) -> Result<()> {
        self.verify_volume_rollback_roots(&self.volume_snapshot_rollback_roots(path)?)
    }

    fn volume_snapshot_rollback_roots(&self, path: &str) -> Result<VolumeRollbackRoots> {
        let (snapshot_id, snapshot_reference, snapshot_root) = self.open_volume_snapshot(path)?;
        let (source_path, captured_root) =
            self.validate_volume_snapshot(path, snapshot_reference, &snapshot_root)?;
        let current = self.open_volume(&source_path)?;
        if volume_read_only_from_catalog(&self.root.catalog, &source_path)? {
            return Err(PoolRuntimeError::InvalidSnapshot("source volume is read-only"));
        }
        self.ensure_volume_not_exported(current.dataset_id, "restoring a volume snapshot")?;
        if current.root.geometry == captured_root.geometry
            && current.root.map_root == captured_root.map_root
        {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "restore target already matches the captured volume state",
            ));
        }
        self.require_local_volume_root_change(current.dataset_id)?;
        Ok(VolumeRollbackRoots {
            snapshot_id, snapshot_reference, snapshot_root, source_path, captured_root, current,
        })
    }

    fn verify_volume_rollback_roots(&self, roots: &VolumeRollbackRoots) -> Result<()> {
        self.verify_complete_volume_snapshot(
            roots.snapshot_reference,
            &roots.snapshot_root,
            roots.captured_root.clone(),
        )
    }

    fn ensure_volume_rollback_publishable(&self) -> Result<()> {
        self.ensure_publishable()?;
        if self.pool.is_read_only() {
            return Err(StoreError::ReadOnly { operation: "restore volume snapshot" }.into());
        }
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume snapshot restore",
            ));
        }
        Ok(())
    }

    fn select_volume_rollback(
        &mut self,
        path: &str,
        roots: VolumeRollbackRoots,
        offline: bool,
    ) -> Result<VolumeSnapshotRestoreResult> {
        let VolumeRollbackRoots { snapshot_id, snapshot_root, source_path, captured_root, current, .. } = roots;

        let generation = next_generation(current.root.generation.max(captured_root.generation))?;
        let resize_generation = next_generation(
            current
                .root
                .resize_generation
                .max(captured_root.resize_generation),
        )?;
        let snapshot_generation = current
            .root
            .snapshot_generation
            .max(snapshot_root.snapshot_generation);
        let restored_root = VolumeRoot {
            geometry: captured_root.geometry,
            generation,
            resize_generation,
            snapshot_generation,
            map_root: captured_root.map_root,
        };
        let bytes = encode_volume_root(&restored_root);
        let reference = make_dataset_root_ref(
            current.dataset_id, DatasetRootKind::Volume, generation, &bytes,
        );
        let mut next = self.next_dataset_root(reference)?;
        self.check_root_for_selection(&mut next)?;
        // The snapshot already retains the map. Only the new semantic root
        // has to be staged as a dependency of the Pool checkpoint.
        let dependencies = [(reference.object_key, bytes.as_slice())];
        if self.root.replicated_volume.is_none()
            && self.external_mutation_deadline.is_none()
            && self.pool.redundancy_policy() == (PoolRedundancyPolicy::Replicated { copies: 1 })
            && !self.root.member_next_records.is_empty()
        {
            self.publish_root_with_required_dependencies(next, &dependencies, None)?;
        } else if self.root.replicated_volume.is_none()
            && self.external_mutation_deadline.is_none()
            && self.pool.has_complete_raw_protection_mirror()
        {
            // Price both roots before either is staged. Neither the old
            // volume map nor the next recovery's reserve is free space.
            let protected = self.held_administrative_payload_bytes()?;
            if offline
                && protected == 0
                && self.pool.properties().low_watermark_bytes == 0
                && self.pool.has_raw_online_checkpoint_work()
            {
                let len = self.quote_dataset_root_replacement(&mut next);
                let need = self
                    .pool
                    .data_object_append_cost(len as u64)?
                    .checked_add(self.pool.data_object_append_cost(bytes.len() as u64)?)
                    .ok_or(StoreError::NoSpace)?;
                if self
                    .pool
                    .raw_checkpoint_payload_limit(1)?
                    .is_some_and(|credit| credit < need)
                {
                    // This mirror turn changes inventory, not the selected
                    // Pool root. Reprice the actual tails below even if the
                    // scan declines or moves only one member.
                    self.checkpoint_raw_retirement(
                        None,
                        &[],
                        |_, _| false,
                        volume_retirement::CheckpointCaller::OfflineRollback,
                    )?;
                }
            }
            self.publish_root_with_required_dependencies(next, &dependencies, Some(protected))?;
        } else {
            self.stage_immutable_dependencies(&dependencies)?;
            self.publish_root(next)?;
        }

        Ok(VolumeSnapshotRestoreResult {
            snapshot: volume_snapshot_summary(
                path,
                snapshot_id,
                &source_path,
                &snapshot_root,
                &captured_root,
            ),
            geometry: restored_root.geometry,
            generation,
            resize_generation,
            snapshot_generation,
        })
    }

    /// Atomically remove a volume snapshot's catalog entry and typed root,
    /// then hand its unreachable immutable graph to Pool deletion.
    pub fn destroy_volume_snapshot(&mut self, path: &str) -> Result<VolumeSnapshotDestroyResult> {
        self.destroy_volume_snapshot_inner(path, None)
    }

    /// Delete only the exact snapshot admitted before writable recovery.
    /// The caller holds the exported Pool claim and has activated its labels.
    pub fn destroy_admitted_volume_snapshot(
        &mut self,
        path: &str,
        admitted: DatasetRootRef,
    ) -> Result<VolumeSnapshotDestroyResult> {
        if self.exported_named_history_overflow() {
            self.ensure_publishable()?;
            let (reference, next, _) = self.plan_volume_snapshot_destroy(path, Some(admitted))?;
            self.prepare_volume_release(reference, &next)?;
            // Retire only already-unreachable history. This does not select
            // the deletion or use bytes whose last reference it will remove.
            self.checkpoint_exported_named_history()?;
        }
        self.destroy_volume_snapshot_inner(path, Some(admitted))
    }

    fn destroy_volume_snapshot_inner(
        &mut self,
        path: &str,
        admitted: Option<DatasetRootRef>,
    ) -> Result<VolumeSnapshotDestroyResult> {
        self.ensure_publishable()?;
        let (snapshot_reference, next, summary) = self.plan_volume_snapshot_destroy(path, admitted)?;
        let candidate_objects = self.publish_volume_release(snapshot_reference, next)?;
        let reclaim = self.finish_volume_reclaim(candidate_objects);
        Ok(VolumeSnapshotDestroyResult {
            snapshot: summary,
            reclaim,
        })
    }

    /// Validate the snapshot, catalog lineage and reclaim candidates without
    /// writing the Pool. The writer rechecks them after recovery.
    pub fn check_volume_snapshot_destroy(&self, path: &str) -> Result<DatasetRootRef> {
        let (reference, next, _) = self.plan_volume_snapshot_destroy(path, None)?;
        self.prepare_volume_release(reference, &next)?;
        Ok(reference)
    }

    fn plan_volume_snapshot_destroy(
        &self,
        path: &str,
        admitted: Option<DatasetRootRef>,
    ) -> Result<(DatasetRootRef, CanonicalPoolRoot, VolumeSnapshotSummary)> {
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume snapshot destroy",
            ));
        }
        let (snapshot_id, snapshot_reference, snapshot_root) = self.open_volume_snapshot(path)?;
        if admitted.is_some_and(|reference| reference != snapshot_reference) {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "destroy target changed identity during writable recovery",
            ));
        }
        self.ensure_volume_not_exported(snapshot_id, "destroying the exported snapshot")?;
        let (source_path, source_root) =
            self.validate_volume_snapshot(path, snapshot_reference, &snapshot_root)?;
        let summary = volume_snapshot_summary(
            path,
            snapshot_id,
            &source_path,
            &snapshot_root,
            &source_root,
        );

        let mut next = self.root.clone();
        next.catalog.edit().destroy(path)?;
        next.dataset_roots.remove(&snapshot_id);
        next.generation = next_generation(next.generation)?;
        Ok((snapshot_reference, next, summary))
    }

    /// Atomically create one writable volume clone from a canonical snapshot.
    ///
    /// The clone receives its own stable dataset identity and typed volume
    /// root. Its initial immutable map may share the captured snapshot graph;
    /// later writes publish target-namespaced chunks and map nodes.
    pub fn create_volume_clone(
        &mut self,
        clone_path: &str,
        snapshot_path: &str,
    ) -> Result<VolumeCloneSummary> {
        self.ensure_volume_clone_publishable()?;
        let roots = self.volume_clone_roots(clone_path, snapshot_path)?;
        self.verify_volume_clone_roots(&roots)?;
        let prepared = self.prepare_volume_clone(clone_path, snapshot_path, roots)?;
        self.publish_volume_clone(prepared)
    }

    /// Check the entire clone admission without writing, returning the selected
    /// source snapshot and the identity of the destination parent, if any.
    pub fn check_volume_clone_creation(
        &self, clone_path: &str, snapshot_path: &str,
    ) -> Result<VolumeCloneAdmission> {
        let roots = self.volume_clone_roots(clone_path, snapshot_path)?;
        self.verify_volume_clone_roots(&roots)?;
        let admission = roots.admission;
        self.prepare_volume_clone(clone_path, snapshot_path, roots)?;
        Ok(admission)
    }

    /// Publish only if the admitted snapshot and destination parent are still
    /// selected after writable recovery under the same Pool claim.
    pub fn create_admitted_volume_clone(
        &mut self, clone_path: &str, snapshot_path: &str, admitted: VolumeCloneAdmission,
    ) -> Result<VolumeCloneSummary> {
        self.ensure_volume_clone_publishable()?;
        let prepare = |runtime: &Self| {
            let roots = runtime.volume_clone_roots(clone_path, snapshot_path)?;
            admitted.require_exact(roots.admission)?;
            runtime.verify_volume_clone_roots(&roots)?;
            runtime.prepare_volume_clone(clone_path, snapshot_path, roots)
        };
        let mut prepared = prepare(self)?;
        if self.exported_named_history_overflow() {
            self.validate_root_candidate(&prepared.next)?;
            drop(prepared);
            self.checkpoint_exported_named_history()?;
            // The new inventory must still authenticate the same snapshot.
            // Allocate the clone identity from the generation that publishes it.
            prepared = prepare(self)?;
        }
        self.publish_volume_clone(prepared)
    }

    fn volume_clone_roots(&self, clone_path: &str, snapshot_path: &str) -> Result<VolumeCloneRoots> {
        if clone_path.contains('@') {
            return Err(PoolRuntimeError::InvalidVolume(
                "clone target must be an ordinary dataset path",
            ));
        }
        if self.root.catalog.contains(clone_path) {
            return Err(PoolRuntimeError::InvalidVolume(
                "clone target already exists",
            ));
        }

        let parent = self.root.catalog.check_creation_parent(clone_path)?;

        let (snapshot_id, snapshot_reference, snapshot_root) =
            self.open_volume_snapshot(snapshot_path)?;
        let (source_path, captured_root) =
            self.validate_volume_snapshot(snapshot_path, snapshot_reference, &snapshot_root)?;
        Ok(VolumeCloneRoots {
            admission: VolumeCloneAdmission { snapshot_reference, parent },
            source_path,
            snapshot_id,
            snapshot: snapshot_root,
            captured: captured_root,
        })
    }

    fn verify_volume_clone_roots(&self, roots: &VolumeCloneRoots) -> Result<()> {
        self.verify_complete_volume_snapshot(
            roots.admission.snapshot_reference, &roots.snapshot, roots.captured.clone(),
        )
    }

    fn prepare_volume_clone(
        &self, clone_path: &str, snapshot_path: &str, roots: VolumeCloneRoots,
    ) -> Result<PreparedVolumeClone> {
        let VolumeCloneRoots {
            source_path, snapshot_id, snapshot: snapshot_root, captured: captured_root, ..
        } = roots;
        // A retained snapshot can seed several incarnations of the same
        // name. Allocate from this publication, not from snapshot lineage.
        let clone_id = self.next_named_dataset_id()?;

        let clone_bytes = encode_volume_root(&captured_root);
        let clone_reference = make_dataset_root_ref(
            clone_id,
            DatasetRootKind::Volume,
            captured_root.generation,
            &clone_bytes,
        );
        let mut next = self.root.clone();
        let pool_generation = next_generation(next.generation)?;
        let (_, _, _, _, source_flags, _) = next
            .catalog
            .get_by_id(&snapshot_root.source_reference.dataset_id)
            .ok_or(PoolRuntimeError::InvalidSnapshot(
                "snapshot source is missing from the catalog",
            ))?;
        let clone_flags =
            DatasetFlags::from_bits(source_flags.bits() & !DatasetFlags::READONLY.bits())
                .union(DatasetFlags::CLONE)
                .union(DatasetFlags::CHECKSUMS);
        next.catalog.edit().create(
            clone_path,
            clone_id,
            DatasetType::Volume,
            pool_generation,
            Vec::new(),
            clone_flags,
            self.root.catalog.sync_guarantee(&source_path)?,
        )?;
        next.catalog.edit().set_lineage_parent(clone_path, snapshot_id)?;
        next.catalog.edit().publish_root(clone_path)?;
        next.dataset_roots.insert(clone_id, clone_reference);
        next.generation = pool_generation;

        let summary = VolumeCloneSummary {
            path: clone_path.to_string(),
            clone_id,
            source_snapshot_path: snapshot_path.to_string(),
            source_snapshot_id: snapshot_id,
            source_volume_path: source_path,
            source_volume_id: snapshot_root.source_reference.dataset_id,
            generation: captured_root.generation,
            geometry: captured_root.geometry,
            promoted: false,
        };
        Ok(PreparedVolumeClone { next, clone_reference, clone_bytes, summary })
    }

    fn ensure_volume_clone_publishable(&self) -> Result<()> {
        self.ensure_publishable()?;
        if self.pool.is_read_only() {
            return Err(StoreError::ReadOnly { operation: "create volume clone" }.into());
        }
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume clone creation",
            ));
        }
        Ok(())
    }

    fn publish_volume_clone(
        &mut self, prepared: PreparedVolumeClone,
    ) -> Result<VolumeCloneSummary> {
        let PreparedVolumeClone { mut next, clone_reference, clone_bytes, summary } = prepared;
        self.check_root_for_selection(&mut next)?;
        if let Some(protected) = self.protected_coupled_raw_root_bytes()? {
            self.publish_root_with_required_dependencies(
                next,
                &[(clone_reference.object_key, &clone_bytes)],
                Some(protected),
            )?;
        } else {
            self.pool.put(
                DeviceIoClass::Data,
                clone_reference.object_key,
                &clone_bytes,
            )?;
            self.pool.sync_all()?;
            self.publish_root(next)?;
        }

        Ok(summary)
    }

    /// Resolve and validate an unpromoted clone without publishing any changes.
    pub fn check_volume_clone_change(
        &self,
        path: &str,
        change: VolumeCloneChange,
    ) -> Result<VolumeCloneSummary> {
        self.plan_volume_clone_change(path, change).map(|(summary, _)| summary)
    }

    /// Admit the exact typed clone, its lineage and a bounded release plan
    /// without writing. The exported owner must check them again after recovery.
    pub fn check_volume_clone_destroy(&self, path: &str) -> Result<VolumeCloneDestroyAdmission> {
        let (_, next, admitted) = self.plan_volume_clone_destroy(path, None)?;
        self.prepare_volume_release(admitted.clone_root, &next)?;
        Ok(admitted)
    }

    fn plan_volume_clone_change(
        &self,
        path: &str,
        change: VolumeCloneChange,
    ) -> Result<(VolumeCloneSummary, CanonicalPoolRoot)> {
        let (summary, clone_root) = self.open_volume_clone(path)?;
        let mut next = self.root.clone();
        match change {
            VolumeCloneChange::Promote => {
                self.ensure_volume_not_exported(summary.clone_id, "promoting the volume clone")?;
                next.catalog.edit().promote_clone(path)?;
                // Promotion keeps this exact volume map after it drops the
                // snapshot lineage. Authenticate the retained entry point.
                verify_volume_map_root(&self.pool, &clone_root)?;
            }
            VolumeCloneChange::Delete => {
                self.ensure_volume_not_exported(summary.clone_id, "destroying the volume clone")?;
                self.require_local_volume_root_change(summary.clone_id)?;
                next.catalog.edit().destroy(path)?;
                next.dataset_roots.remove(&summary.clone_id);
            }
        }
        next.generation = next_generation(next.generation)?;
        Ok((summary, next))
    }

    /// Atomically sever one volume clone's snapshot lineage.
    pub fn promote_volume_clone(&mut self, path: &str) -> Result<VolumeCloneSummary> {
        self.ensure_publishable()?;
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume clone promotion",
            ));
        }
        let (mut summary, next) = self.plan_volume_clone_change(path, VolumeCloneChange::Promote)?;
        self.publish_root(next)?;
        summary.promoted = true;
        Ok(summary)
    }

    /// Atomically remove one unpromoted volume clone's catalog and root.
    pub fn destroy_volume_clone(&mut self, path: &str) -> Result<VolumeCloneDestroyResult> {
        self.destroy_volume_clone_inner(path, None)
    }

    /// Delete only the admitted clone under the recovered exported claim.
    pub fn destroy_admitted_volume_clone(
        &mut self,
        path: &str,
        admitted: VolumeCloneDestroyAdmission,
    ) -> Result<VolumeCloneDestroyResult> {
        if self.exported_named_history_overflow() {
            self.ensure_publishable()?;
            let (_, next, observed) = self.plan_volume_clone_destroy(path, Some(admitted))?;
            self.prepare_volume_release(observed.clone_root, &next)?;
            drop(next);
            self.checkpoint_exported_named_history()?;
        }
        self.destroy_checked_volume_clone(path, admitted)
    }

    /// Delete only the clone and lineage validated before mounted retirement.
    pub fn destroy_checked_volume_clone(
        &mut self, path: &str, admitted: VolumeCloneDestroyAdmission,
    ) -> Result<VolumeCloneDestroyResult> {
        self.destroy_volume_clone_inner(path, Some(admitted))
    }

    fn destroy_volume_clone_inner(
        &mut self,
        path: &str,
        admitted: Option<VolumeCloneDestroyAdmission>,
    ) -> Result<VolumeCloneDestroyResult> {
        self.ensure_publishable()?;
        let (summary, next, observed) = self.plan_volume_clone_destroy(path, admitted)?;
        let candidate_objects = self.publish_volume_release(observed.clone_root, next)?;
        let reclaim = self.finish_volume_reclaim(candidate_objects);
        Ok(VolumeCloneDestroyResult { clone: summary, reclaim })
    }

    fn plan_volume_clone_destroy(
        &self,
        path: &str,
        admitted: Option<VolumeCloneDestroyAdmission>,
    ) -> Result<(VolumeCloneSummary, CanonicalPoolRoot, VolumeCloneDestroyAdmission)> {
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume clone destroy",
            ));
        }
        let (summary, next) = self.plan_volume_clone_change(path, VolumeCloneChange::Delete)?;
        let root = |id| self.dataset_root(id).ok_or(PoolRuntimeError::MissingRoot(id));
        let observed = VolumeCloneDestroyAdmission {
            clone_root: root(summary.clone_id)?,
            snapshot_root: root(summary.source_snapshot_id)?,
        };
        if admitted.is_some_and(|expected| expected != observed) {
            return Err(PoolRuntimeError::InvalidVolume(
                "clone identity or lineage changed during writable recovery",
            ));
        }
        self.validate_root_candidate(&next)?;
        Ok((summary, next, observed))
    }

    /// Validate the volume, catalog removal and reclaim candidates without
    /// writing the Pool. Bind the exact typed root for the recovered writer.
    pub fn check_volume_destroy(&self, path: &str) -> Result<DatasetRootRef> {
        let (reference, next) = self.plan_volume_destroy(path, None)?;
        self.prepare_volume_release(reference, &next)?;
        Ok(reference)
    }

    fn plan_volume_destroy(
        &self,
        path: &str,
        admitted: Option<DatasetRootRef>,
    ) -> Result<(DatasetRootRef, CanonicalPoolRoot)> {
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume destroy",
            ));
        }
        let dataset_id = self.open_volume(path)?.dataset_id;
        self.ensure_volume_not_exported(dataset_id, "destroying the volume")?;
        self.require_local_volume_root_change(dataset_id)?;
        if self
            .list_volume_snapshots()?
            .iter()
            .any(|snapshot| snapshot.source_dataset_id == dataset_id)
        {
            return Err(PoolRuntimeError::InvalidVolume(
                "volume has snapshots; destroy them before destroying the volume",
            ));
        }
        let released_reference = self
            .root
            .dataset_roots
            .get(&dataset_id)
            .ok_or(PoolRuntimeError::MissingRoot(dataset_id))?;
        if admitted.is_some_and(|reference| reference != released_reference) {
            return Err(PoolRuntimeError::InvalidVolume(
                "destroy target changed identity during writable recovery",
            ));
        }
        let mut next = self.root.clone();
        next.catalog.edit().destroy(path)?;
        next.dataset_roots.remove(&dataset_id);
        next.generation = next_generation(next.generation)?;
        Ok((released_reference, next))
    }

    /// Atomically remove one volume's catalog entry and typed root, then hand
    /// its unreachable immutable graph to Pool deletion.
    pub fn destroy_volume(&mut self, path: &str) -> Result<VolumeDestroyResult> {
        self.destroy_volume_inner(path, None)
    }

    /// Delete only the admitted typed volume under the fixed-roster claim.
    pub fn destroy_admitted_volume(
        &mut self,
        path: &str,
        admitted: DatasetRootRef,
    ) -> Result<VolumeDestroyResult> {
        if self.exported_named_history_overflow() {
            self.ensure_publishable()?;
            let (reference, next) = self.plan_volume_destroy(path, Some(admitted))?;
            self.validate_root_candidate(&next)?;
            self.prepare_volume_release(reference, &next)?;
            // A history turn must retain the still-selected victim. Only
            // the ordinary publisher below can nominate its last links.
            self.checkpoint_exported_named_history()?;
        }
        self.destroy_volume_inner(path, Some(admitted))
    }

    /// Replan a mounted deletion against the exact admitted typed root.
    pub fn destroy_checked_volume(
        &mut self,
        path: &str,
        admitted: DatasetRootRef,
    ) -> Result<VolumeDestroyResult> {
        self.destroy_volume_inner(path, Some(admitted))
    }

    fn destroy_volume_inner(
        &mut self,
        path: &str,
        admitted: Option<DatasetRootRef>,
    ) -> Result<VolumeDestroyResult> {
        self.ensure_publishable()?;
        let (released_reference, next) = self.plan_volume_destroy(path, admitted)?;
        let candidate_objects = self.publish_volume_release(released_reference, next)?;
        let reclaim = self.finish_volume_reclaim(candidate_objects);
        Ok(VolumeDestroyResult {
            dataset_id: released_reference.dataset_id,
            reclaim,
        })
    }

    /// Atomically remove one filesystem catalog entry and its typed root.
    /// Filesystem-owned transaction/content reclamation remains with the
    /// filesystem retention walker after canonical reachability is removed.
    pub fn destroy_filesystem(&mut self, path: &str) -> Result<DatasetId> {
        self.ensure_publishable()?;
        if self.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before filesystem destroy",
            ));
        }
        let dataset_id = self.root.catalog.lookup(path)?;
        if dataset_id == ROOT_DATASET_ID {
            return Err(PoolRuntimeError::CorruptRoot(
                "root filesystem cannot be destroyed",
            ));
        }
        let (_, _, dataset_type, _, _, lifecycle_state) = self
            .root
            .catalog
            .get_by_id(&dataset_id)
            .ok_or(PoolRuntimeError::CorruptRoot(
                "filesystem catalog lookup lost dataset identity",
            ))?;
        if dataset_type != DatasetType::Filesystem || lifecycle_state.to_u8() != 0 {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "filesystem destroy target is not an active filesystem",
            ));
        }
        if !self.root.catalog.list_children(path)?.is_empty() {
            return Err(PoolRuntimeError::InvalidFilesystem(
                "filesystem has child datasets; destroy them first",
            ));
        }
        for (entry_path, _entry_id, entry_type, _, _, _) in self.root.catalog.list_all() {
            if entry_type == DatasetType::Snapshot
                && self.root.catalog.lineage_parent(&entry_path)? == Some(dataset_id)
            {
                return Err(PoolRuntimeError::InvalidFilesystem(
                    "filesystem has snapshots; destroy them first",
                ));
            }
        }
        let reference = self
            .root
            .dataset_roots
            .get(&dataset_id)
            .ok_or(PoolRuntimeError::MissingRoot(dataset_id))?;
        if reference.kind != DatasetRootKind::Filesystem {
            return Err(PoolRuntimeError::WrongRootType {
                dataset_id,
                expected: DatasetRootKind::Filesystem,
                actual: reference.kind,
            });
        }

        let mut next = self.root.clone();
        next.catalog.edit().destroy(path)?;
        next.dataset_roots.remove(&dataset_id);
        next.filesystem_reclaim_indexes.remove(&dataset_id);
        next.file_reservations.set(dataset_id, 0)?;
        next.generation = next_generation(next.generation)?;
        self.publish_administrative_root(next)?;
        Ok(dataset_id)
    }

    /// Open a named volume as a detached dataset handle. The Pool runtime
    /// remains with its owner, so several filesystem and volume handles can be
    /// open while the owner serializes durable publication.
    pub fn open_volume(&self, path: &str) -> Result<PoolVolume> {
        let id = self.root.catalog.lookup(path)?;
        let (_, _, dataset_type, _, _, _) =
            self.root
                .catalog
                .get_by_id(&id)
                .ok_or(PoolRuntimeError::CorruptRoot(
                    "catalog lookup lost dataset identity",
                ))?;
        if dataset_type != DatasetType::Volume {
            return Err(PoolRuntimeError::WrongRootType {
                dataset_id: id,
                expected: DatasetRootKind::Volume,
                actual: DatasetRootKind::from_dataset_type(dataset_type),
            });
        }
        let reference = self
            .root
            .dataset_roots
            .get(&id)
            .ok_or(PoolRuntimeError::MissingRoot(id))?;
        let root = decode_volume_root(&load_immutable_object(&self.pool, reference)?)?;
        if root.generation != reference.semantic_generation {
            return Err(PoolRuntimeError::InvalidVolume(
                "volume root generation differs from typed reference",
            ));
        }
        Ok(PoolVolume {
            dataset_id: id,
            committed_reference: reference,
            root,
            dirty_ranges: BTreeMap::new(),
            dirty_window: self.dirty_window(),
            range_append_bytes: 0,
            staged_discard: false,
            export_pin: None,
            read_pin: VolumeReadPin::new(&self.volume_read_pins, reference)?,
            claim: PayloadClaim::new_volume(&self.pending_payload),
        })
    }

    /// Authenticate a committed named volume and all objects reachable from
    /// its map. Merely validating the root object cannot establish data custody.
    pub fn verify_volume_commit(
        &self,
        path: &str,
        dataset: [u8; 16],
        digest: [u8; 32],
    ) -> Result<VolumeGeometry> {
        let volume = self.open_volume(path)?;
        if volume.dataset_id != DatasetId::from_bytes(dataset)
            || volume.committed_reference.digest != digest
        {
            return Err(PoolRuntimeError::InvalidVolume(
                "recovered volume does not match the expected identity and root",
            ));
        }
        visit_volume_root_object_keys(&self.pool, &volume.root, &mut |_| ())?;
        Ok(volume.geometry())
    }

    /// Open one named volume for an exclusive real block export.
    ///
    /// The returned handle owns a process-local pin. Dropping it releases the
    /// pin exactly once; no transient export state is written into the
    /// canonical Pool root or a host-side file.
    pub fn open_volume_export(&self, path: &str) -> Result<PoolVolume> {
        let mut volume = self.open_volume(path)?;
        if self
            .root
            .replicated_volume
            .is_some_and(|b| b.dataset == volume.dataset_id)
        {
            return Err(PoolRuntimeError::InvalidVolume(
                "replicated volume requires the voter quorum",
            ));
        }
        // Open and resolve against the same committed catalog, under the Pool
        // owner's lock or mounted borrow. A staged edit is not authority.
        let read_only = volume_read_only_from_catalog(&self.root.catalog, path)?;
        if let Some(pending) = &self.pending_metadata {
            if pending.catalog.lookup(path).ok() != Some(volume.dataset_id)
                || volume_read_only_from_catalog(&pending.catalog, path)? != read_only
            {
                return Err(PoolRuntimeError::InvalidVolume(
                    "publish or discard pending access authority before attaching",
                ));
            }
        }
        volume.export_pin = Some(self.active_volume_exports.pin(volume.dataset_id, path, read_only)?);
        Ok(volume)
    }

    /// Open the exact captured geometry and data map as a read-only block
    /// export. The retained source root pins all of its reachable data even
    /// if the live volume's head has moved. A writable Pool may still
    /// publish other datasets, but cannot mutate this pinned export.
    pub fn open_volume_snapshot_export(&self, path: &str) -> Result<PoolVolume> {
        let (snapshot_id, reference, snapshot) = self.open_volume_snapshot(path)?;
        let (_, root) = self.validate_volume_snapshot(path, reference, &snapshot)?;
        let source = snapshot.source_reference;
        Ok(PoolVolume {
            dataset_id: snapshot_id,
            committed_reference: source,
            root,
            dirty_ranges: BTreeMap::new(),
            dirty_window: self.dirty_window(),
            range_append_bytes: 0,
            staged_discard: false,
            export_pin: Some(self.active_volume_exports.pin(snapshot_id, path, true)?),
            read_pin: VolumeReadPin::new(&self.volume_read_pins, source)?,
            claim: PayloadClaim::new(&self.pending_payload),
        })
    }

    /// A named block device's mode is fixed until it detaches. Check under
    /// the same owner borrow before editing its property or lineage.
    pub fn ensure_volume_export_lineage_inactive(
        &self,
        path: &str,
        operation: &'static str,
    ) -> Result<()> {
        if let Some(dataset_id) = self.active_volume_exports.under(path) {
            return Err(PoolRuntimeError::VolumeExportActive { dataset_id, operation });
        }
        Ok(())
    }

    fn ensure_volume_not_exported(
        &self,
        dataset_id: DatasetId,
        operation: &'static str,
    ) -> Result<()> {
        if self.active_volume_exports.contains(dataset_id) {
            return Err(PoolRuntimeError::VolumeExportActive {
                dataset_id,
                operation,
            });
        }
        Ok(())
    }

    fn open_volume_snapshot(
        &self,
        path: &str,
    ) -> Result<(DatasetId, DatasetRootRef, SnapshotRoot)> {
        let snapshot_id = self.root.catalog.snapshot_lookup(path)?;
        let reference = self
            .root
            .dataset_roots
            .get(&snapshot_id)
            .ok_or(PoolRuntimeError::MissingRoot(snapshot_id))?;
        if reference.kind != DatasetRootKind::Snapshot {
            return Err(PoolRuntimeError::WrongRootType {
                dataset_id: snapshot_id,
                expected: DatasetRootKind::Snapshot,
                actual: reference.kind,
            });
        }
        let root = self.load_snapshot_root(snapshot_id)?;
        if root.source_reference.kind != DatasetRootKind::Volume {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot is not a Pool volume snapshot",
            ));
        }
        Ok((snapshot_id, reference, root))
    }

    fn validate_volume_snapshot(
        &self,
        path: &str,
        snapshot_reference: DatasetRootRef,
        root: &SnapshotRoot,
    ) -> Result<(String, VolumeRoot)> {
        if snapshot_reference.kind != DatasetRootKind::Snapshot
            || root.source_reference.kind != DatasetRootKind::Volume
        {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "volume snapshot has the wrong source or target root type",
            ));
        }
        if root.snapshot_generation == 0
            || root.snapshot_generation != snapshot_reference.semantic_generation
        {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "volume snapshot generation is invalid",
            ));
        }
        let source_path = volume_snapshot_source_path(path)?.to_string();
        let source_id = self.root.catalog.lookup(&source_path)?;
        if source_id != root.source_reference.dataset_id {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source identity does not match its target path",
            ));
        }
        let (_, _, source_type, _, _, _) =
            self.root
                .catalog
                .get_by_id(&source_id)
                .ok_or(PoolRuntimeError::InvalidSnapshot(
                    "snapshot source is missing from the catalog",
                ))?;
        if source_type != DatasetType::Volume {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source is not a volume",
            ));
        }
        let source_root =
            decode_volume_root(&load_immutable_object(&self.pool, root.source_reference)?)?;
        if source_root.generation != root.source_reference.semantic_generation {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "captured volume generation differs from its exact root reference",
            ));
        }
        Ok((source_path, source_root))
    }

    /// Most recent released-volume reclaim attempt, including an automatic
    /// reopen attempt when durable cursors were present.
    #[must_use]
    pub fn last_volume_reclaim_outcome(&self) -> &VolumeReclaimOutcome {
        &self.last_volume_reclaim
    }

    /// Includes completed cursors still awaiting selected removal. No plan or
    /// member reads; both counts describe the current in-memory selected root.
    #[must_use]
    pub fn volume_reclaim_debt(&self) -> VolumeReclaimDebt {
        VolumeReclaimDebt {
            pending_plans: self.root.volume_reclaim_cursors.len() as u64,
            pending_objects: self.pending_volume_reclaim_objects(),
        }
    }

    /// Durable released-volume candidate debt still awaiting Pool deletion.
    #[must_use]
    pub fn pending_volume_reclaim_objects(&self) -> u64 {
        self.root
            .volume_reclaim_cursors
            .iter()
            .map(|cursor| cursor.candidate_count.saturating_sub(cursor.next_index))
            .sum()
    }

    /// Hand off unreachable filesystem objects without borrowing a held
    /// writer's append credit. The filesystem owns reachability and must
    /// leave declined objects queued rather than using serial deletion.
    pub fn try_delete_unreachable_raw_batch(
        &mut self,
        keys: &[ObjectKey],
        permits_payload: impl FnMut(&[u8]) -> bool,
    ) -> Result<Vec<ObjectKey>> {
        let max_append_bytes = if self.raw_reclaim_requires_funding() {
            let (turns, floor) = self.reclaim_payload_budget(self.root.file_reservations.total)?;
            Some(self.pool.raw_checkpoint_payload_limit(turns.max(1))?.unwrap_or(0).saturating_sub(floor))
        } else {
            None
        };
        Ok(self.pool.try_delete_unreachable_raw_batch(keys, permits_payload, max_append_bytes)?)
    }

    /// Optional raw reclaim must use a funded prefix while any file grant
    /// or pending writer holds append credit, even when the owner is idle.
    pub fn raw_reclaim_requires_funding(&self) -> bool {
        (self.root.file_reservations.total != 0 || self.pending_payload.total() != 0)
            && (self.pool.has_single_raw_checkpoint_inventory()
                || self.pool.has_complete_raw_protection_mirror())
    }

    fn has_release_cursor(&self) -> bool {
        !self.root.volume_reclaim_cursors.is_empty() && self.may_drain_mounted_volume() && !self.pool.is_read_only()
    }

    /// The existing administrative and guarded service keeps its quiet rule.
    pub fn has_mounted_volume_reclaim_work(&self) -> bool {
        self.has_release_cursor() && self.pending_payload.total() == 0
            && (self.pool.has_single_raw_checkpoint_inventory() || self.pool.has_complete_raw_protection_mirror()
                || self.pool.has_complete_raw_retirement_erasure())
    }

    #[cfg(target_os = "linux")]
    pub fn has_private_volume_release_work(&self) -> bool {
        self.has_release_cursor() && self.publisher.idle() && !self.pool.host_selector_busy()
            && self.pending_payload.private_release_budget(0).is_some()
    }

    /// A live claim grants no media right. The original, quiescent import
    /// turn must remain held through the verified deletion and selection.
    #[cfg(target_os = "linux")]
    pub fn resume_hosted_private_volume_release(&mut self, turn: &tidefs_local_object_store::pool::transactions::CheckpointTurn,
        limit: usize) -> Result<usize> {
        if !self.has_private_volume_release_work() || !turn.is_maintenance() { return Ok(0); }
        let Some(host) = turn.publication_host() else { return Ok(0); };
        self.pool.require_host(host)?;
        if host.transactions().installing() || !self.pool.private_cursor_append_ready() { return Ok(0); }
        let Some((turns, held)) = self.pending_payload.private_release_budget(self.volume_write_file_floor()?) else {
            return Ok(0);
        };
        let Some(floor) = self.pool.raw_writer_floor(turns, held)? else { return Ok(0); };
        volume_retirement::resume_private_release(self, turn, limit, floor)
    }

    /// Advance one bounded prefix of an already selected release plan.
    pub fn resume_mounted_volume_reclaim(&mut self, limit: usize) -> Result<usize> {
        volume_retirement::resume_bounded_release(self, limit)
    }

    /// A mirror inventory or reclaim turn must leave held append credit alone.
    pub fn raw_mirror_checkpoint_waits_for_payload_claims(&self) -> bool {
        self.pending_payload.total() != 0 && self.pool.has_complete_raw_protection_mirror()
    }

    /// Mounted file, volume and idle turns must notice the same history
    /// limit before append pressure. Neither hint authorizes retirement.
    pub fn has_mounted_raw_checkpoint_work(&self) -> bool {
        self.pool.has_raw_online_checkpoint_work()
            || (!self.raw_mirror_checkpoint_waits_for_payload_claims() && self.mounted_mirror_near_scan_limit())
    }

    pub fn has_raw_idle_consolidation_work(&self, repack: RawRepack) -> bool {
        self.may_drain_mounted_volume() && self.pending_payload.total() == 0
            && self.root.file_reservations.total == 0 && self.pool.raw_idle_consolidation_due(repack)
    }

    pub fn has_idle_named_volume_retirement_work(&self) -> bool {
        self.named_volume_retirement_pending && self.has_quiescent_raw_singleton_without_file_grants()
            && self.pool.has_raw_idle_named_volume_checkpoint_work(volume_retirement::MAX_ROOT_BIRTHS)
    }

    /// A successful discard or a recovered fragmented window can schedule
    /// the same check. Neither nominates a key; authenticated history must
    /// still protect current roots, held readers and snapshots.
    pub fn checkpoint_idle_named_volume_retirement(&mut self) -> Result<u64> {
        if !self.has_idle_named_volume_retirement_work() { return Ok(0); }
        let (bytes, _) = self.checkpoint_raw_retirement(
            None, &[], |_, _| false, volume_retirement::CheckpointCaller::IdleNamedVolume,
        )?;
        if bytes != 0 {
            self.named_volume_retirement_pending = false;
        }
        Ok(bytes)
    }

    pub fn consolidate_raw_idle_window(&mut self, repack: RawRepack) -> Result<u64> {
        if !self.has_raw_idle_consolidation_work(repack) {
            return Ok(0);
        }
        self.ensure_publishable()?;
        let expected = self.selected_canonical_predecessor_digest()?;
        Ok(self.pool.consolidate_idle_raw_window(expected, repack)?)
    }

    /// A named mutation may offer an early mounted singleton turn before
    /// appending. Held claims and file reservations keep their placement.
    pub fn mounted_singleton_named_history_due(&self) -> bool {
        self.may_drain_mounted_volume()
            && self.pending_payload.total() == 0
            && self.root.file_reservations.total == 0
            && self.pool.has_single_raw_checkpoint_inventory()
            && self.pool.has_raw_birth_checkpoint_work(volume_retirement::MAX_ROOT_BIRTHS)
    }

    /// Administrative mutations can drive a due turn even when no volume
    /// attachment is scheduling it. Never take a writer's held capacity.
    pub fn mounted_admin_named_history_due(&self) -> bool {
        self.mounted_singleton_named_history_due()
            || (self.may_drain_mounted_volume()
                && self.pending_payload.total() == 0
                && self.root.file_reservations.total == 0
                && self.mounted_mirror_near_scan_limit())
    }

    fn mounted_mirror_near_scan_limit(&self) -> bool {
        self.pool.has_raw_mirror_birth_checkpoint_work(volume_retirement::MAX_ROOT_BIRTHS)
    }

    /// Signal all live exports without walking the registry. A blocked file
    /// checkpoint never waits for a volume while it holds the owner.
    pub fn request_mounted_volume_writeback(&self) {
        if self.mounted_volume_writeback_due() {
            self.active_volume_exports.writeback_generation.store(self.generation(), Ordering::Relaxed);
        }
    }

    /// Check live pressure even after a notification. This does not admit
    /// a checkpoint under a held claim.
    pub fn mounted_volume_writeback_due(&self) -> bool {
        self.root.file_reservations.total != 0
            && self.may_drain_mounted_volume()
            && self.mounted_mirror_near_scan_limit()
    }

    fn may_drain_mounted_volume(&self) -> bool {
        self.root.replicated_volume.is_none()
            && self.external_mutation_deadline.is_none()
            && self.pending_metadata.is_none()
            && !self.publication_requires_reopen()
    }

    /// Nominate obsolete Pool-owned graph objects from verified superseded
    /// roots and select the existing raw inventory under this same owner.
    /// A complete scan is required before spending its nomination history.
    pub fn checkpoint_mounted_raw_retirement(
        &mut self,
        latest: Option<ObjectKey>,
        files: &[ObjectKey],
        permits_file_payload: impl FnMut(ObjectKey, &[u8]) -> bool,
        before_volume_write: bool,
    ) -> Result<(u64, Vec<ObjectKey>)> {
        self.checkpoint_raw_retirement(
            latest,
            files,
            permits_file_payload,
            volume_retirement::CheckpointCaller::Mounted { before_volume_write },
        )
    }

    fn checkpoint_raw_retirement(
        &mut self,
        latest: Option<ObjectKey>,
        files: &[ObjectKey],
        permits_file_payload: impl FnMut(ObjectKey, &[u8]) -> bool,
        caller: volume_retirement::CheckpointCaller,
    ) -> Result<(u64, Vec<ObjectKey>)> {
        match volume_retirement::checkpoint(self, latest, files, permits_file_payload, caller) {
            // Write admission may be the caller that discovers the fence.
            // Preserve its cause, but report it as a storage failure on
            // this request as well as on all subsequent mutations.
            Err(PoolRuntimeError::Store(error)) if self.publication_requires_reopen() => {
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            result => result,
        }
    }

    pub fn standalone_checkpoint_closed(&self) -> bool {
        self.standalone_turn.closed()
    }

    pub fn standalone_checkpoint_admission(&self) -> Arc<StandaloneCheckpointAdmission> {
        Arc::clone(&self.standalone_turn)
    }

    pub fn standalone_checkpoint_turn_needed(&self) -> bool {
        self.external_mutation_deadline.is_none()
            && self.root.replicated_volume.is_none()
            && self.pending_metadata.is_none()
            && self.pending_payload.total() == 0
            && !self.publication_requires_reopen()
            && self.pool.raw_singleton_checkpoint_needed()
    }

    /// Do not change mounted append credit under a held payload or file
    /// grant. The mounted owner checks its own filesystem quiescence.
    pub fn mounted_singleton_write_retry_needed(&self) -> bool {
        self.standalone_checkpoint_turn_needed()
            && self.root.file_reservations.total == 0
            && !self.pool.raw_singleton_read_pins_active()
    }

    /// A quiesced mounted turn can prune authenticated named history before
    /// the first inventory or a later discard exhausts its staging room.
    pub fn funded_mounted_named_turn_due(&self) -> Result<bool> {
        let mirror = self.root.file_reservations.total != 0
            && self.may_drain_mounted_volume() && self.pending_payload.total() == 0
            && self.pool.has_complete_raw_protection_mirror();
        Ok((mirror || self.mounted_volume_grant_checkpoint_eligible())
            && self.pool.raw_funded_named_turn_due(volume_retirement::MAX_ROOT_BIRTHS,
                self.volume_write_file_floor()?, self.named_volume_retirement_pending))
    }

    pub fn funded_mounted_named_turn(&mut self) -> Result<bool> {
        if !self.funded_mounted_named_turn_due()? { return Ok(false); }
        let floor = self.volume_write_file_floor()?;
        match volume_retirement::funded_named_turn(self, floor) {
            Err(PoolRuntimeError::Store(error)) if self.publication_requires_reopen() => {
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            result => result,
        }
    }

    /// A grant-preserving checkpoint may only run without dirty claims.
    pub fn mounted_volume_grant_checkpoint_eligible(&self) -> bool {
        self.root.file_reservations.total != 0 && self.volume_claim_checkpoint_eligible()
    }

    pub fn has_quiescent_raw_singleton_without_file_grants(&self) -> bool {
        self.root.file_reservations.total == 0 && self.volume_claim_checkpoint_eligible()
    }

    fn volume_claim_checkpoint_eligible(&self) -> bool {
        self.may_drain_mounted_volume() && self.pending_payload.total() == 0
            && self.pool.has_single_raw_checkpoint_inventory()
    }

    pub fn standalone_checkpoint_pins_active(&self) -> bool {
        self.pool.raw_singleton_read_pins_active()
    }

    pub fn finish_standalone_checkpoint_turn(&mut self, turn: &StandaloneCheckpointTurn<'_>) -> Result<()> {
        assert!(std::ptr::eq(turn.0, &*self.standalone_turn));
        if self.standalone_checkpoint_turn_needed() {
            self.checkpoint_raw_retirement(
                None,
                &[],
                |_, _| false,
                volume_retirement::CheckpointCaller::Standalone,
            )?;
        }
        Ok(())
    }

    /// Verify the named volume, then prepare its quiesced Pool for a later
    /// native read-only claim. The caller still owns export and label custody.
    pub fn checkpoint_volume_for_readonly_handoff(&mut self, path: &str) -> Result<u64> {
        self.ensure_publishable()?;
        let has_volume_pins = !self.volume_read_pins.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner).roots.is_empty();
        if self.external_mutation_deadline.is_some() || self.root.replicated_volume.is_some()
            || self.root.pack_directory.is_some() || !self.root.volume_reclaim_cursors.is_empty()
            || self.pending_metadata.is_some() || self.pending_payload.total() != 0 || has_volume_pins
        {
            return Err(PoolRuntimeError::InvalidVolume("native handoff requires a quiesced local Pool"));
        }
        {
            let volume = self.open_volume(path)?;
            visit_volume_root_object_keys(&self.pool, &volume.root, &mut |_| ())?;
        }
        Ok(self.pool.checkpoint_raw_for_readonly_handoff()?)
    }

    /// One quiescent turn. A completed queue or named history handoff
    /// yields the owner before any physical relocation can follow it.
    fn advance_standalone_retirement(&mut self) -> Result<bool> {
        if self.standalone_turn.closed() { return Ok(false); }
        if (self.pool.has_single_raw_checkpoint_inventory() || self.pool.has_complete_raw_retirement_erasure())
            && volume_retirement::resume_bounded_release(self, 16)? != 0
        {
            return Ok(false);
        }
        if self.checkpoint_idle_named_volume_retirement()? != 0 { return Ok(false); }
        self.checkpoint_standalone_raw_retirement()?;
        Ok(true)
    }

    /// Synchronous owner without a host registration.
    pub fn service_standalone_raw_idle(&mut self) -> Result<()> {
        if self.advance_standalone_retirement()? {
            self.consolidate_raw_idle_window(RawRepack::Idle)?;
        }
        Ok(())
    }

    /// Whether a bounded exclusive turn is indicated before preparing a
    /// named edit. This does not grant allocation or retirement authority.
    pub fn exported_named_history_overflow(&self) -> bool {
        self.pool.raw_singleton_has_named_history_overflow(
            volume_retirement::MAX_ROOT_BIRTHS,
            volume_retirement::MAX_EXPORTED_NAMED_ROOT_BIRTHS,
        )
    }

    /// Retire bounded named history before validated named administration under
    /// the fixed-roster writable import claim.
    /// Only this exclusive singleton path uses the larger recovery bound.
    pub fn checkpoint_exported_named_history(&mut self) -> Result<()> {
        self.checkpoint_exported_named_history_inner(false)
    }

    /// After validating resize under the complete exported roster claim,
    /// also allow paired retirement of bounded legacy mirror history.
    pub fn checkpoint_exported_resize_history(&mut self) -> Result<()> {
        self.checkpoint_exported_named_history_inner(true)
    }

    fn checkpoint_exported_named_history_inner(&mut self, allow_mirror_overflow: bool) -> Result<()> {
        if self.standalone_turn.closed()
            || self.external_mutation_deadline.is_some()
            || self.root.replicated_volume.is_some()
            || self.pending_metadata.is_some()
            || self.publication_requires_reopen()
            || self.pending_payload.total() != 0
        {
            return Ok(());
        }
        let singleton = self.pool.has_single_raw_checkpoint_inventory();
        let mirror_overflow = allow_mirror_overflow
            && self.root.file_reservations.total == 0
            && self.pool.raw_mirror_has_named_history_overflow(
                volume_retirement::MAX_ROOT_BIRTHS,
                volume_retirement::MAX_EXPORTED_NAMED_ROOT_BIRTHS,
            );
        if !(singleton || mirror_overflow) {
            return Ok(());
        }
        self.ensure_publishable()?;
        let result = if mirror_overflow || self.exported_named_history_overflow() {
            volume_retirement::retire_exported_named_history_overflow(self)
        } else {
            self.checkpoint_raw_retirement(
                None,
                &[],
                |_, _| false,
                volume_retirement::CheckpointCaller::Standalone,
            )
            .map(|_| ())
        };
        match result {
            Err(PoolRuntimeError::Store(error)) if self.publication_requires_reopen() => {
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            result => result,
        }
    }

    /// Reuse the Pool's named retirement path at a clean write admission
    /// boundary. Never touch held append credit.
    pub fn checkpoint_standalone_raw_retirement(&mut self) -> Result<()> {
        if self.standalone_turn.closed() || self.external_mutation_deadline.is_some()
            || self.publication_requires_reopen()
            || self.pending_payload.total() != 0
            || !(self.pool.has_single_raw_checkpoint_inventory() || self.pool.has_complete_raw_protection_mirror())
        {
            return Ok(());
        }
        self.checkpoint_raw_retirement(
            None,
            &[],
            |_, _| false,
            volume_retirement::CheckpointCaller::Standalone,
        )?;
        Ok(())
    }

    fn publish_volume_release(
        &mut self,
        released_reference: DatasetRootRef,
        next: CanonicalPoolRoot,
    ) -> Result<u64> {
        let candidates = self.prepare_volume_release(released_reference, &next)?;
        if candidates.is_empty() {
            if let Some(held) = self.protected_volume_release_bytes()? {
                self.validate_root_publication(&next)?;
                self.publish_root_with_required_dependencies(next, &[], Some(held))?;
            } else {
                self.publish_administrative_root(next)?;
            }
            return Ok(0);
        }
        self.publish_nonempty_volume_reclaim_plans(released_reference, next, &candidates)?;
        Ok(candidates.len() as u64)
    }

    fn prepare_volume_release(
        &self,
        released_reference: DatasetRootRef,
        next: &CanonicalPoolRoot,
    ) -> Result<Vec<ObjectKey>> {
        if next.volume_reclaim_cursors.len() >= MAX_PENDING_VOLUME_RECLAIM_PLANS {
            return Err(PoolRuntimeError::InvalidVolume(
                "released-volume reclaim plan limit reached",
            ));
        }
        let candidates = volume_reclaim_candidates(&self.pool, released_reference, next)?;
        if candidates.len() > MAX_VOLUME_RECLAIM_PLAN_KEYS {
            return Err(PoolRuntimeError::InvalidVolume(
                "released-volume reclaim plan exceeds the bounded object limit",
            ));
        }
        let _ = self.volume_release_chunks(next, &candidates)?;
        Ok(candidates)
    }

    fn volume_release_chunks<'a>(
        &self,
        next: &CanonicalPoolRoot,
        candidates: &'a [ObjectKey],
    ) -> Result<std::slice::Chunks<'a, ObjectKey>> {
        let limit = if self.can_protect_coupled_raw_root() || self.pool.has_complete_raw_retirement_erasure() {
            volume_retirement::MOUNTED_RELEASE_SCAN_LIMIT
        } else {
            MAX_VOLUME_RECLAIM_PLAN_KEYS
        };
        let chunks = candidates.chunks(limit);
        if chunks.len() > MAX_PENDING_VOLUME_RECLAIM_PLANS.saturating_sub(next.volume_reclaim_cursors.len()) {
            return Err(PoolRuntimeError::InvalidVolume(
                "released-volume reclaim plan limit reached",
            ));
        }
        Ok(chunks)
    }

    fn protected_volume_release_bytes(&self) -> Result<Option<u64>> {
        if !self.pool.has_raw_two_plus_one_layout() {
            return self.protected_coupled_raw_root_bytes();
        }
        if self.external_mutation_deadline.is_some() || !self.pool.has_complete_raw_retirement_erasure() {
            return Err(StoreError::NoSpace.into());
        }
        Ok(Some(self.held_administrative_payload_bytes()?))
    }

    fn publish_nonempty_volume_reclaim_plans(
        &mut self,
        reference: DatasetRootRef,
        mut next: CanonicalPoolRoot,
        candidates: &[ObjectKey],
    ) -> Result<Vec<ObjectKey>> {
        debug_assert!((1..=MAX_VOLUME_RECLAIM_PLAN_KEYS).contains(&candidates.len()));
        let protected = self.protected_volume_release_bytes()?;
        let chunks = self.volume_release_chunks(&next, candidates)?;
        let mut plans = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let bytes = encode_volume_reclaim_plan(chunk);
            let digest = *blake3::hash(&bytes).as_bytes();
            let plan = ImmutableObjectRef {
                object_key: volume_reclaim_plan_key(reference, next.generation, digest),
                digest,
            };
            Arc::make_mut(&mut next.volume_reclaim_cursors).push(VolumeReclaimCursor {
                plan,
                candidate_count: chunk.len() as u64,
                next_index: 0,
            });
            plans.push((plan.object_key, bytes));
        }
        self.check_root_for_selection(&mut next)?;
        let entries = plans.iter().map(|(key, bytes)| (*key, bytes.as_slice())).collect::<Vec<_>>();
        if protected.is_some() {
            self.publish_root_with_required_dependencies(next, &entries, protected)?;
        } else {
            self.stage_immutable_dependencies(&entries)?;
            self.publish_root(next)?;
        }
        Ok(plans.into_iter().map(|(key, _)| key).collect())
    }

    fn finish_volume_reclaim(&mut self, candidate_objects: u64) -> VolumeReclaimOutcome {
        let mut outcome = self.resume_volume_reclaim(VOLUME_RECLAIM_HANDOFF_LIMIT, volume_retirement::ReleaseScope::Online);
        outcome.candidate_objects = candidate_objects;
        self.last_volume_reclaim = outcome.clone();
        outcome
    }

    fn resume_volume_reclaim(
        &mut self, limit: usize, scope: volume_retirement::ReleaseScope,
    ) -> VolumeReclaimOutcome {
        let pending_objects = self.pending_volume_reclaim_objects();
        let mut outcome = VolumeReclaimOutcome {
            candidate_objects: pending_objects,
            pending_objects,
            pending_plans: self.root.volume_reclaim_cursors.len() as u64,
            ..VolumeReclaimOutcome::default()
        };
        if self.publication_requires_reopen() {
            outcome.handoff_error = Some(PoolRuntimeError::PublicationRequiresReopen.to_string());
            return outcome;
        }
        // A selected cursor can wait for a later destroy or writable reopen.
        // The separate deletion-and-cursor handoff is not priced against
        // outstanding writes, so it cannot run while those claims are held.
        if self.root.volume_reclaim_cursors.is_empty() || self.pending_payload.total() != 0 {
            return outcome;
        }
        let mirror = self.pool.has_complete_raw_protection_mirror();
        let erasure = self.pool.has_complete_raw_retirement_erasure();
        if self.pool.has_raw_two_plus_one_layout() && !erasure {
            return outcome;
        }
        if erasure || self.pool.has_single_raw_checkpoint_inventory()
            || (mirror && (scope == volume_retirement::ReleaseScope::Online
                || self.root.file_reservations.total != 0))
        {
            // Share the bounded mounted batch, even when the mirror has no
            // file grant. Ordinary deletion leaves old births and reclaim
            // rows that a later named-history turn cannot discharge here.
            // Once it has a bounded protection graph, refusal leaves the
            // plan pending. Do not retry with an unpriced serial deletion.
            if self.has_mounted_volume_reclaim_work() {
                match volume_retirement::administrative_release_protection(self, scope) {
                    Ok(Some(protection)) => {
                        let mut remaining = limit;
                        while remaining != 0 {
                            match volume_retirement::resume_protected_release(self, remaining, &protection) {
                                Ok(0) => break,
                                Ok(advanced) => {
                                    remaining -= advanced;
                                    outcome.handed_off_objects += self.last_volume_reclaim.handed_off_objects;
                                }
                                Err(error) => {
                                    outcome.handoff_error = Some(error.to_string());
                                    break;
                                }
                            }
                        }
                        outcome.pending_objects = self.pending_volume_reclaim_objects();
                        outcome.pending_plans = self.root.volume_reclaim_cursors.len() as u64;
                        return outcome;
                    }
                    Ok(None) => (),
                    Err(error) => {
                        outcome.handoff_error = Some(error.to_string());
                        return outcome;
                    }
                }
            }
            if erasure || self.root.file_reservations.total != 0 {
                // Without a complete protection view and the funded path,
                // never use unpriced writes against a selected file grant.
                return outcome;
            }
        }
        let protected: BTreeSet<_> = match canonical_root_object_keys_for(&self.pool, &self.root) {
            Ok(keys) => keys.into_iter().collect(),
            Err(error) => {
                outcome.handoff_error = Some(error.to_string());
                return outcome;
            }
        };
        let held = match self.detached_volume_read_keys(&protected) {
            Ok(keys) => keys,
            Err(error) => {
                outcome.handoff_error = Some(error.to_string());
                return outcome;
            }
        };

        let mut remaining = limit;
        let mut plan_index = 0;
        while let Some(cursor) = self.root.volume_reclaim_cursors.get(plan_index).copied() {
            if cursor.next_index < cursor.candidate_count {
                if remaining == 0 {
                    break;
                }
                let plan = match load_volume_reclaim_plan(&self.pool, cursor.plan) {
                    Ok(plan) => plan,
                    Err(error) => {
                        outcome.handoff_error = Some(error.to_string());
                        break;
                    }
                };
                if plan.len() as u64 != cursor.candidate_count {
                    outcome.handoff_error = Some(
                        PoolRuntimeError::CorruptRoot(
                            "volume-reclaim plan count differs from its cursor",
                        )
                        .to_string(),
                    );
                    break;
                }
                let start = match usize::try_from(cursor.next_index) {
                    Ok(start) if start <= plan.len() => start,
                    _ => {
                        outcome.handoff_error = Some(
                            PoolRuntimeError::CorruptRoot(
                                "volume-reclaim cursor index is outside its plan",
                            )
                            .to_string(),
                        );
                        break;
                    }
                };
                let end = start.saturating_add(remaining).min(plan.len());
                let mut advanced = 0usize;
                let mut handed_off = 0usize;
                for key in &plan[start..end] {
                    remaining -= 1;
                    if protected.contains(key) {
                        advanced += 1;
                        continue;
                    }
                    if held.contains(key) {
                        break;
                    }
                    match self.pool.delete(DeviceIoClass::Data, *key) {
                        Ok(_) => {
                            advanced += 1;
                            handed_off += 1;
                        }
                        Err(error) => {
                            outcome.handoff_error = Some(error.to_string());
                            break;
                        }
                    }
                }
                if advanced == 0 {
                    if outcome.handoff_error.is_some() {
                        break;
                    }
                    plan_index += 1;
                    continue;
                }
                outcome.handed_off_objects =
                    outcome.handed_off_objects.saturating_add(handed_off as u64);
                let mut next = self.root.clone();
                next.generation = match next_generation(next.generation) {
                    Ok(generation) => generation,
                    Err(error) => {
                        outcome.handoff_error = Some(error.to_string());
                        break;
                    }
                };
                Arc::make_mut(&mut next.volume_reclaim_cursors)[plan_index].next_index =
                    cursor.next_index.saturating_add(advanced as u64);
                if let Err(error) = self.publish_root(next) {
                    outcome.handoff_error = Some(error.to_string());
                    break;
                }
                if outcome.handoff_error.is_some() {
                    break;
                }
                if advanced < end - start {
                    // This plan still owns the parked key. Another plan can
                    // make progress without waiting for this handle to close.
                    plan_index += 1;
                }
                continue;
            }

            // A completed cursor no longer needs the plan body. Delete the
            // plan first while retaining the cursor as an idempotent cleanup
            // marker; a crash before cursor removal retries this delete
            // without dereferencing the absent plan.
            if let Err(error) = self
                .pool
                .delete(DeviceIoClass::Data, cursor.plan.object_key)
            {
                outcome.handoff_error = Some(error.to_string());
                break;
            }
            let mut next = self.root.clone();
            next.generation = match next_generation(next.generation) {
                Ok(generation) => generation,
                Err(error) => {
                    outcome.handoff_error = Some(error.to_string());
                    break;
                }
            };
            Arc::make_mut(&mut next.volume_reclaim_cursors).remove(plan_index);
            if let Err(error) = self.publish_root(next) {
                outcome.handoff_error = Some(error.to_string());
                break;
            }
        }

        outcome.pending_objects = self.pending_volume_reclaim_objects();
        outcome.pending_plans = self.root.volume_reclaim_cursors.len() as u64;
        outcome
    }

    fn detached_volume_read_keys(
        &self,
        protected: &BTreeSet<ObjectKey>,
    ) -> Result<BTreeSet<ObjectKey>> {
        // The caller holds exclusive runtime authority. Since handles open
        // and advance their pins only through that owner, a concurrent drop
        // can only make this snapshot more conservative.
        let roots: Vec<_> = self
            .volume_read_pins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .roots
            .values()
            .copied()
            .filter(|root| !protected.contains(&root.object_key))
            .collect();
        let mut held = BTreeSet::new();
        for root in roots {
            if held.insert(root.object_key) {
                let volume = decode_volume_root(&load_immutable_object(&self.pool, root)?)?;
                visit_volume_root_object_keys(&self.pool, &volume, &mut |key| {
                    held.insert(key);
                })?;
            }
        }
        Ok(held)
    }

    fn stage_immutable_dependencies(&mut self, entries: &[(ObjectKey, &[u8])]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let staged_bytes = entries.iter().fold(0u64, |total, (_, bytes)| {
            total.saturating_add(bytes.len() as u64)
        });
        self.pool
            .check_write_admission(DeviceIoClass::Data, staged_bytes)?;
        self.pool.prepare_canonical_root_dependencies(entries)?;
        Ok(())
    }

    /// Whether this owner can price one ordinary administrative checkpoint.
    pub fn can_protect_ordinary_root(&self) -> bool {
        self.external_mutation_deadline.is_none() && self.pool.has_single_raw_checkpoint_inventory()
    }

    /// One existing selected filesystem can be projected without touching
    /// catalog membership. This is not permission for split publication,
    /// reclaim of another dataset's queue, or a later guarded write.
    pub fn can_project_filesystem(&self, id: DatasetId) -> bool {
        self.projection_source(id).is_some()
    }

    fn projection_source(&self, id: DatasetId) -> Option<DatasetRootRef> {
        if !self.can_protect_ordinary_root() || self.pending_metadata.is_some() { return None; }
        self.dataset_root(id).filter(|row| row.dataset_id == id && row.kind == DatasetRootKind::Filesystem)
    }

    /// One coupled dependency and selector plan can protect pending data on
    /// these complete raw rosters. Split staging still requires a singleton.
    pub fn can_protect_coupled_raw_root(&self) -> bool {
        self.external_mutation_deadline.is_none()
            && (self.pool.has_single_raw_checkpoint_inventory()
                || self.pool.has_complete_raw_protection_mirror())
    }

    /// Singleton admission for split administrative root staging. Keep
    /// credit for pending writes, selected file promises and the raw reserve.
    fn protected_ordinary_root_bytes(&self) -> Result<Option<u64>> {
        if !self.can_protect_ordinary_root() {
            return Ok(None);
        }
        Ok(Some(self.held_administrative_payload_bytes()?))
    }

    /// Publish a catalog or property edit with no new immutable dependencies.
    fn publish_administrative_root(&mut self, next: CanonicalPoolRoot) -> Result<()> {
        if let Some(protected) = self.protected_coupled_raw_root_bytes()? {
            self.validate_root_publication(&next)?;
            self.publish_root_with_required_dependencies(next, &[], Some(protected))
        } else {
            self.publish_root(next)
        }
    }

    fn protected_coupled_raw_root_bytes(&self) -> Result<Option<u64>> {
        if !self.can_protect_coupled_raw_root() {
            return Ok(None);
        }
        Ok(Some(self.held_administrative_payload_bytes()?))
    }

    fn held_administrative_payload_bytes(&self) -> Result<u64> {
        self.held_payload_with_grants(self.root.file_reservations.total)
    }

    /// Only a locally selected file grant may request one bounded relocation.
    /// Moving retained bytes gives no credit until the real claim is rechecked.
    pub fn make_file_grant_room(&mut self, id: DatasetId, local_floor: u64,
        dirty_siblings: impl Iterator<Item = (DatasetId, u64)>, demand: u64) -> Result<bool> {
        if self.external_mutation_deadline.is_some() || self.root.replicated_volume.is_some()
            || self.pending_payload.total() != 0 || self.filesystem_reserved_bytes(id) == 0
        {
            return Ok(false);
        }
        self.ensure_writable_owner("prepare file grant conversion")?;
        // A successor must cover the same unconverted grants as the real
        // claim. Only the current writer's eligible unwritten suffix is credit.
        let Some(logical) = self.other_file_reservations(id, dirty_siblings)
            .and_then(|peers| peers.checked_add(local_floor)) else { return Ok(false) };
        let Some(required) = self.file_append_floor(logical)?.checked_add(demand) else { return Ok(false) };
        Ok(self.pool.make_raw_grant_append_room(required)?)
    }

    #[cfg(target_os = "linux")]
    pub fn host_body_pressure(&self) -> bool {
        self.may_drain_mounted_volume() && self.pool.host_file_prefix_layout_supported()
            && self.held_reclaim_payload_bytes(self.root.file_reservations.total)
                .is_ok_and(|floor| self.pool.host_body_pressure(floor))
    }

    #[cfg(target_os = "linux")]
    pub fn host_body_refill_due(&self) -> bool {
        self.may_drain_mounted_volume() && self.pool.host_file_prefix_layout_supported()
            && self.held_reclaim_payload_bytes(self.root.file_reservations.total)
                .is_ok_and(|floor| self.pool.host_body_refill_due(floor))
    }

    /// Prepare the admitted local import before either carrier can expose
    /// a host. Writable raw layouts use the same Store runway preparation;
    /// a clean refusal keeps the normal guarded path. This operation is
    /// not a foreground refill and is never called from a serving request.
    #[cfg(target_os = "linux")]
    pub fn register_serving_host(&mut self, cap: Option<u8>, writable: bool)
        -> std::io::Result<tidefs_local_object_store::host_io::HostIo>
    {
        if self.publication_requires_reopen() {
            return Err(std::io::Error::other("Pool needs recovery before host registration"));
        }
        if writable {
            self.ensure_writable_owner("prepare hosted Pool writer").map_err(std::io::Error::other)?;
        }
        self.set_import_dirty_limit(tidefs_local_object_store::host_io::import_dirty_mib()?)?;
        self.pool.prepare_serving_claim(writable && self.may_drain_mounted_volume())?;
        if writable && !self.pool.hosted_selection_pending() {
            self.warm_host_body().map_err(std::io::Error::other)?;
        }
        self.pool.join_host_io(cap)
    }

    /// Fund a hosted runway without draining already accepted dirty work.
    /// The maintenance floor includes every outstanding file/volume claim.
    #[cfg(target_os = "linux")]
    pub fn warm_host_body(&mut self) -> Result<bool> {
        if !self.may_drain_mounted_volume() || !self.pool.host_file_prefix_layout_supported() {
            return Ok(false);
        }
        let floor = self.held_reclaim_payload_bytes(self.root.file_reservations.total)?;
        match self.pool.warm_host_body(floor) {
            Ok(ready) => Ok(ready),
            Err(StoreError::NoSpace) if !self.pool.mutation_requires_reopen() => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn held_reclaim_payload_bytes(&self, unwritten: u64) -> Result<u64> {
        Ok(self.reclaim_payload_budget(unwritten)?.1)
    }

    fn reclaim_payload_budget(&self, unwritten: u64) -> Result<(u64, u64)> {
        let backing = self.file_append_floor(unwritten)?;
        let (turns, held) = self.pending_payload
            .maintenance_turn_budget(self.pool.file_conversion_workspace(unwritten))
            .ok_or(StoreError::NoSpace)?;
        Ok((turns, held.checked_add(backing).ok_or(StoreError::NoSpace)?))
    }

    fn held_independent_file_payload(&self, floor: u64) -> Result<u64> {
        self.pending_payload.protected_turn_floor().ok_or(StoreError::NoSpace)?
            .checked_add(self.independent_file_grant_floor(floor)?)
            .ok_or_else(|| StoreError::NoSpace.into())
    }

    fn held_payload_with_grants(&self, floor: u64) -> Result<u64> {
        Ok(self.pending_payload.protected_turn_floor().ok_or(StoreError::NoSpace)?
            .checked_add(self.file_append_floor(floor)?)
            .ok_or(StoreError::NoSpace)?)
    }

    // Keep the old commitments until selection and cover every writer's
    // increase before the first append, including a possible receipt refill.
    fn protect_root_growth(&self, held: u64, len: usize) -> Result<u64> {
        if len as u64 <= self.canonical_root_len {
            return Ok(held);
        }
        let price = self.pool.data_object_append_cost(len as u64)?;
        self.pending_payload.growth(price).and_then(|extra| held.checked_add(extra))
            .ok_or_else(|| StoreError::NoSpace.into())
    }

    fn publish_root_with_required_dependencies(
        &mut self,
        next: CanonicalPoolRoot,
        entries: &[(ObjectKey, &[u8])],
        protected_data: Option<u64>,
    ) -> Result<()> {
        self.publish_funded_root(next, entries, protected_data, None, false)
    }

    fn publish_funded_root(
        &mut self,
        mut next: CanonicalPoolRoot,
        entries: &[(ObjectKey, &[u8])],
        protected_data: Option<u64>,
        secure_external: Option<&mut dyn FnMut(&Pool) -> tidefs_local_object_store::Result<()>>,
        mounted_mirror_retirement: bool,
    ) -> Result<()> {
        self.check_root_for_selection(&mut next)?;
        // With fixed-width member rows, preparing dependencies changes
        // the frontiers, not the size of the canonical encoding.
        next.member_next_records = self.pool.raw_member_next_records();
        let len = next.encoded_len();
        let protected_data = protected_data.map(|bytes| self.protect_root_growth(bytes, len)).transpose()?;
        let mut started = false;
        let encode = |frontiers| {
            next.member_next_records = frontiers;
            next.encode_for_selection()
        };
        let result = if let Some(secure) = secure_external {
            let protected = protected_data.ok_or(PoolRuntimeError::CorruptRoot(
                "external dependency requires protected root admission",
            ))?;
            self.pool.put_canonical_root_with_external_dependency(entries, len, protected, &mut started, secure, encode)
        } else if mounted_mirror_retirement {
            let protected = protected_data.ok_or(PoolRuntimeError::CorruptRoot(
                "mounted mirror retirement requires protected root admission",
            ))?;
            self.pool.put_canonical_root_with_mounted_mirror_dependencies(entries, len, protected, &mut started, encode)
        } else {
            self.pool.put_canonical_root_with_dependencies(entries, len, protected_data, &mut started, encode)
        };
        self.finish_coupled_publication(next, len, started, result)
    }

    fn finish_coupled_publication(&mut self, next: CanonicalPoolRoot, len: usize, started: bool,
        result: tidefs_local_object_store::Result<bool>,
    ) -> Result<()> {
        match result {
            Ok(pool_barrier_complete) => self.finish_root_publication(next, len, pool_barrier_complete),
            Err(error) if started => {
                self.pending_payload.fence();
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn check_root_for_selection(&self, next: &mut CanonicalPoolRoot) -> Result<()> {
        self.ensure_publishable()?;
        if next.generation != next_generation(self.root.generation)? {
            return Err(PoolRuntimeError::CorruptRoot("canonical candidate has a different predecessor generation"));
        }
        if let Some(checked) = &next.checked_predecessor {
            if !std::ptr::eq(checked.owner.as_ptr(), Arc::as_ptr(&self.pending_payload))
                || checked.generation != self.root.generation
                || checked.digest != self.selected_canonical_digest
            {
                return Err(PoolRuntimeError::CorruptRoot("checked canonical predecessor changed"));
            }
        } else {
            self.validate_root_candidate(next)?;
            next.checked_predecessor = Some(CheckedPredecessor {
                owner: Arc::downgrade(&self.pending_payload),
                generation: self.root.generation, digest: self.selected_canonical_digest,
            });
        }
        if !next.can_settle(&self.root) {
            return Err(PoolRuntimeError::CorruptRoot("canonical candidate cannot settle its tables without copying"));
        }
        // A clean decline may have reached a previous route's encoder.
        // The next route must produce its own encoding evidence.
        next.encoded_selection = None;
        Ok(())
    }

    fn validate_root_publication(&self, next: &CanonicalPoolRoot) -> Result<()> {
        self.ensure_publishable()?;
        self.validate_root_candidate(next)
    }

    fn validate_root_candidate(&self, next: &CanonicalPoolRoot) -> Result<()> {
        if next.pack_directory.is_some() && next.replicated_volume.is_some() {
            return Err(PoolRuntimeError::InvalidVolume(
                "local pack custody cannot be combined with a voter binding",
            ));
        }
        next.validate_bindings(Some(&self.root))?;
        if let Some(old) = self.root.replicated_volume {
            let new = next.replicated_volume.ok_or(PoolRuntimeError::CorruptRoot(
                "missing replicated volume binding",
            ))?;
            if (old.dataset, old.genesis) != (new.dataset, new.genesis)
                || (old.head == new.head
                    && self.root.dataset_roots.get(&old.dataset)
                        != next.dataset_roots.get(&old.dataset))
            {
                return Err(PoolRuntimeError::InvalidVolume(
                    "replicated volume requires the voter quorum",
                ));
            }
        }
        if next.replicated_volume != self.root.replicated_volume {
            replicated_volume::verify_head(&self.pool, next)?;
        }
        Ok(())
    }

    fn publish_root(&mut self, mut next: CanonicalPoolRoot) -> Result<()> {
        self.check_root_for_selection(&mut next)?;
        // The root's usual strict placement barrier syncs its dependencies
        // and the root records. Capture the record frontiers before
        // appending the root so its own record is not a dependency.
        next.member_next_records = self.pool.raw_member_next_records();
        let bytes = next.encode_for_selection();
        if let Err(error) = self
            .pool
            .put(DeviceIoClass::Data, canonical_pool_root_key(), &bytes)
        {
            self.pending_payload.fence();
            return Err(PoolRuntimeError::PublicationOutcomeUncertain(error));
        }
        self.finish_root_publication(next, bytes.len(), false)
    }

    // Expectation for callers that independently verify the selected
    // receipt. This does not grant custody of a raw birth or member epoch.
    fn selected_canonical_predecessor_digest(&self) -> Result<[u8; 32]> {
        if self.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        self.selected_canonical_digest.ok_or(PoolRuntimeError::CorruptRoot(
            "no verified canonical predecessor payload",
        ))
    }

    fn finish_root_publication(
        &mut self,
        mut next: CanonicalPoolRoot,
        encoded_len: usize,
        pool_barrier_complete: bool,
    ) -> Result<()> {
        let checked = next.checked_predecessor.take().is_some_and(|checked|
            std::ptr::eq(checked.owner.as_ptr(), Arc::as_ptr(&self.pending_payload))
                && checked.generation == self.root.generation && checked.digest == self.selected_canonical_digest);
        let Some((_, _, digest)) = next.encoded_selection.take()
            .filter(|&(generation, len, _)| checked && generation == next.generation && len == encoded_len)
        else {
            self.pending_payload.fence();
            return Err(PoolRuntimeError::PublicationOutcomeUncertain(StoreError::InvalidOptions {
                reason: "settling a canonical root without its exact encoding evidence",
            }));
        };
        if let Err(error) = self.sync_written_root(pool_barrier_complete) {
            self.pending_payload.fence();
            return Err(PoolRuntimeError::PublicationOutcomeUncertain(error));
        }
        if self.canonical_root_len != encoded_len as u64 {
            let price = self.pool.data_object_append_cost(encoded_len as u64);
            if let Err(error) = price.and_then(|p| self.pending_payload.select(p).ok_or(StoreError::NoSpace)) {
                self.pending_payload.fence();
                return Err(PoolRuntimeError::PublicationOutcomeUncertain(error));
            }
            self.canonical_root_len = encoded_len as u64;
        }
        self.raw_canonical_birth = self.pool.raw_canonical_birth();
        if !Arc::ptr_eq(&self.root.catalog.value, &next.catalog.value) {
            let old = std::mem::replace(
                &mut *self.committed_catalog.0.write().unwrap_or_else(|e| e.into_inner()),
                Arc::clone(&next.catalog.value),
            );
            drop(old);
        }
        if !next.preserves_snapshot_bindings(&self.root) {
            self.snapshot_bindings_changed_at = next.generation;
        }
        self.root = next;
        if self.root.settle().is_err() {
            self.pending_payload.fence();
            return Err(PoolRuntimeError::PublicationOutcomeUncertain(StoreError::InvalidOptions {
                reason: "selected canonical table retained another snapshot after issue",
            }));
        }
        self.selected_canonical_digest = Some(digest);
        Ok(())
    }

    /// Fail just the next sync of this owner's written canonical root. Semantic
    /// object writes and earlier barriers still use the real store unchanged.
    #[cfg(feature = "root-sync-fault")]
    #[doc(hidden)]
    pub fn fail_next_root_sync_for_test(&mut self, error: std::io::Error) {
        self.next_root_sync_failure = Some(error);
    }

    fn sync_written_root(&mut self, pool_barrier_complete: bool) -> tidefs_local_object_store::Result<()> {
        #[cfg(feature = "root-sync-fault")]
        if let Some(source) = self.next_root_sync_failure.take() {
            return Err(StoreError::Io {
                operation: "sync written canonical root",
                path: self.pool.raw_primary_store().root().to_owned(),
                source,
            });
        }
        if pool_barrier_complete {
            Ok(())
        } else {
            self.pool.sync_all()
        }
    }

    fn ensure_metadata_candidate(&mut self) {
        self.pending_metadata
            .get_or_insert_with(|| PoolMetadataCandidate {
                catalog: self.root.catalog.value.as_ref().clone(),
            });
    }

    fn ensure_publishable(&self) -> Result<()> {
        self.ensure_writable_owner("canonical Pool publication")
    }

    fn ensure_writable_owner(&self, operation: &'static str) -> Result<()> {
        if self.publication_requires_reopen() {
            return Err(PoolRuntimeError::PublicationRequiresReopen);
        }
        #[cfg(target_os = "linux")]
        self.publisher.require_idle()?;
        self.ensure_external_mutation_authority(operation)
    }

    fn validate_snapshot_roots(&self) -> Result<()> {
        for (path, snapshot_id, dataset_type, _, _, _) in self.root.catalog.list_all() {
            if dataset_type != DatasetType::Snapshot {
                continue;
            }
            let snapshot = self.load_snapshot_root(snapshot_id)?;
            let source_path = snapshot_source_path(&path)?;
            let source_id = self.root.catalog.lookup(source_path)?;
            if source_id != snapshot.source_reference.dataset_id {
                return Err(PoolRuntimeError::InvalidSnapshot(
                    "snapshot source identity does not match its target path",
                ));
            }
            let (_, _, source_type, _, _, _) = self.root.catalog.get_by_id(&source_id).ok_or(
                PoolRuntimeError::InvalidSnapshot("snapshot source is missing from the catalog"),
            )?;
            if DatasetRootKind::from_dataset_type(source_type) != snapshot.source_reference.kind {
                return Err(PoolRuntimeError::InvalidSnapshot(
                    "snapshot source type differs from its exact root reference",
                ));
            }
            let _ = load_immutable_object(&self.pool, snapshot.source_reference)?;
        }
        Ok(())
    }

    fn validate_volume_clones(&self) -> Result<()> {
        for (path, _, dataset_type, _, flags, _) in self.root.catalog.list_all() {
            if dataset_type == DatasetType::Volume && flags.contains(DatasetFlags::CLONE) {
                let _ = self.open_volume_clone(&path)?;
            }
        }
        Ok(())
    }

    fn open_volume_clone(&self, path: &str) -> Result<(VolumeCloneSummary, VolumeRoot)> {
        let clone_id = self.root.catalog.lookup(path)?;
        let (_, _, dataset_type, _, flags, _) =
            self.root
                .catalog
                .get_by_id(&clone_id)
                .ok_or(PoolRuntimeError::CorruptRoot(
                    "clone catalog lookup lost dataset identity",
                ))?;
        if dataset_type != DatasetType::Volume || !flags.contains(DatasetFlags::CLONE) {
            return Err(PoolRuntimeError::InvalidVolume(
                "dataset is not an unpromoted volume clone",
            ));
        }
        if !self.root.catalog.is_published(path)? {
            return Err(PoolRuntimeError::InvalidVolume(
                "volume clone lineage is not published",
            ));
        }
        let source_snapshot_id =
            self.root
                .catalog
                .lineage_parent(path)?
                .ok_or(PoolRuntimeError::InvalidVolume(
                    "volume clone has no snapshot lineage parent",
                ))?;
        let (source_snapshot_path, _, source_type, _, _, _) =
            self.root.catalog.get_by_id(&source_snapshot_id).ok_or(
                PoolRuntimeError::InvalidVolume("volume clone snapshot parent is missing"),
            )?;
        if source_type != DatasetType::Snapshot {
            return Err(PoolRuntimeError::InvalidVolume(
                "volume clone lineage parent is not a snapshot",
            ));
        }
        let snapshot_reference = self
            .root
            .dataset_roots
            .get(&source_snapshot_id)
            .ok_or(PoolRuntimeError::MissingRoot(source_snapshot_id))?;
        let snapshot_root = self.load_snapshot_root(source_snapshot_id)?;
        let (source_volume_path, _source_root) = self.validate_volume_snapshot(
            &source_snapshot_path,
            snapshot_reference,
            &snapshot_root,
        )?;
        let clone = self.open_volume(path)?;
        let summary = VolumeCloneSummary {
            path: path.to_string(),
            clone_id,
            source_snapshot_path,
            source_snapshot_id,
            source_volume_path,
            source_volume_id: snapshot_root.source_reference.dataset_id,
            generation: clone.root.generation,
            geometry: clone.root.geometry,
            promoted: false,
        };
        Ok((summary, clone.root))
    }
}

/// Committed local-volume geometry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeGeometry {
    pub capacity_bytes: u64,
    pub block_size_bytes: u32,
    pub logical_sector_size: u32,
    pub physical_sector_size: u32,
    pub optimal_io_size: u32,
    pub discard_granularity_bytes: u32,
}

/// Committed result of a named-volume resize.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeResizeResult {
    pub geometry: VolumeGeometry,
    pub generation: u64,
    pub resize_generation: u64,
}

/// Truthful progress from released-volume object handoff to `Pool::delete`.
///
/// `candidate_objects` counts released immutable objects selected by the
/// canonical root transition. `handed_off_objects` counts objects for which
/// crash-safe Pool deletion publication completed during this attempt.
/// Candidates reused by a newer canonical live graph are advanced without a
/// delete handoff, so they remain live and the two counts may differ even when
/// no debt remains.
/// `pending_objects` and `pending_plans` remain durable across reopen. This is
/// not a secure-erasure or physical-segment-free claim.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VolumeReclaimOutcome {
    pub candidate_objects: u64,
    pub handed_off_objects: u64,
    pub pending_objects: u64,
    pub pending_plans: u64,
    pub handoff_error: Option<String>,
}

/// Selected named-volume release cursors, not reclaimable byte credit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VolumeReclaimDebt {
    pub pending_plans: u64,
    pub pending_objects: u64,
}

/// Committed destruction of one Pool-backed volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeDestroyResult {
    pub dataset_id: DatasetId,
    pub reclaim: VolumeReclaimOutcome,
}

/// Committed destruction of one canonical Pool volume snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeSnapshotDestroyResult {
    pub snapshot: VolumeSnapshotSummary,
    pub reclaim: VolumeReclaimOutcome,
}

/// Committed destruction of one unpromoted Pool volume clone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeCloneDestroyResult {
    pub clone: VolumeCloneSummary,
    pub reclaim: VolumeReclaimOutcome,
}

/// Operator-visible identity and captured state of one Pool volume snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeSnapshotSummary {
    pub path: String,
    pub snapshot_id: DatasetId,
    pub source_path: String,
    pub source_dataset_id: DatasetId,
    pub source_kind: DatasetRootKind,
    pub source_generation: u64,
    pub snapshot_generation: u64,
    pub geometry: VolumeGeometry,
}

struct VolumeRollbackRoots {
    snapshot_id: DatasetId,
    snapshot_reference: DatasetRootRef,
    snapshot_root: SnapshotRoot,
    source_path: String,
    captured_root: VolumeRoot,
    current: PoolVolume,
}

/// Committed result of restoring a Pool volume snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeSnapshotRestoreResult {
    pub snapshot: VolumeSnapshotSummary,
    pub geometry: VolumeGeometry,
    pub generation: u64,
    pub resize_generation: u64,
    pub snapshot_generation: u64,
}

/// Exact typed volume and validated successor row from exported inspection.
#[derive(PartialEq, Eq)]
pub struct VolumePropertyEditAdmission {
    volume: DatasetRootRef,
    replacement: Vec<u8>,
}

/// Stable catalog identities from a read-only rename preflight.
#[derive(Clone, Copy)]
pub struct DatasetRenameAdmission {
    source: DatasetId,
    parent: Option<DatasetId>,
}

impl DatasetRenameAdmission {
    fn require_exact(self, current: Self) -> Result<()> {
        if self.source != current.source {
            return Err(PoolRuntimeError::DatasetRenameIdentityChanged { entry: "source" });
        }
        if self.parent != current.parent {
            return Err(PoolRuntimeError::DatasetRenameIdentityChanged { entry: "destination parent" });
        }
        Ok(())
    }
}

/// Catalog identities admitted by read-only preparation of an offline clone.
#[derive(Clone, Copy)]
pub struct VolumeCloneAdmission {
    snapshot_reference: DatasetRootRef,
    parent: Option<DatasetId>,
}

impl VolumeCloneAdmission {
    fn require_exact(self, current: Self) -> Result<()> {
        if self.snapshot_reference != current.snapshot_reference {
            return Err(PoolRuntimeError::InvalidSnapshot("clone source changed after admission"));
        }
        if self.parent != current.parent {
            return Err(PoolRuntimeError::InvalidVolume("clone destination parent identity changed after admission"));
        }
        Ok(())
    }
}

struct VolumeCloneRoots {
    admission: VolumeCloneAdmission,
    source_path: String,
    snapshot_id: DatasetId,
    snapshot: SnapshotRoot,
    captured: VolumeRoot,
}

struct PreparedVolumeClone {
    next: CanonicalPoolRoot,
    clone_reference: DatasetRootRef,
    clone_bytes: Vec<u8>,
    summary: VolumeCloneSummary,
}

/// Operator-visible identity and state of one Pool-backed writable clone.
/// Exact clone and retained lineage selected during exported inspection.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct VolumeCloneDestroyAdmission {
    clone_root: DatasetRootRef,
    snapshot_root: DatasetRootRef,
}

/// Catalog edit that requires a published, unpromoted volume clone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeCloneChange {
    Promote,
    Delete,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeCloneSummary {
    pub path: String,
    pub clone_id: DatasetId,
    pub source_snapshot_path: String,
    pub source_snapshot_id: DatasetId,
    pub source_volume_path: String,
    pub source_volume_id: DatasetId,
    pub generation: u64,
    pub geometry: VolumeGeometry,
    pub promoted: bool,
}

impl VolumeGeometry {
    pub fn new(capacity_bytes: u64) -> Result<Self> {
        if capacity_bytes == 0 {
            return Err(PoolRuntimeError::InvalidVolume("capacity must be nonzero"));
        }
        if capacity_bytes % u64::from(DEFAULT_VOLUME_BLOCK_SIZE) != 0 {
            return Err(PoolRuntimeError::InvalidVolume(
                "capacity must be aligned to 4096 bytes",
            ));
        }
        Ok(Self {
            capacity_bytes,
            block_size_bytes: DEFAULT_VOLUME_BLOCK_SIZE,
            logical_sector_size: DEFAULT_VOLUME_BLOCK_SIZE,
            physical_sector_size: DEFAULT_VOLUME_BLOCK_SIZE,
            optimal_io_size: 128 * 1024,
            discard_granularity_bytes: DEFAULT_VOLUME_BLOCK_SIZE,
        })
    }

    fn chunk_count(self) -> u64 {
        self.capacity_bytes.div_ceil(VOLUME_CHUNK_SIZE as u64)
    }

    fn map_level(self) -> u8 {
        volume_root_wire::map_level(self.capacity_bytes)
    }

    #[must_use]
    pub fn block_count(self) -> u64 {
        self.capacity_bytes / u64::from(self.block_size_bytes)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct VolumeRoot {
    geometry: VolumeGeometry,
    generation: u64,
    resize_generation: u64,
    snapshot_generation: u64,
    map_root: Option<ImmutableObjectRef>,
}

impl VolumeRoot {
    fn empty(capacity_bytes: u64) -> Result<Self> {
        Ok(Self {
            geometry: VolumeGeometry::new(capacity_bytes)?,
            generation: 1,
            resize_generation: 1,
            snapshot_generation: 0,
            map_root: None,
        })
    }
}

/// Canonical cross-mode snapshot object selected by a typed Pool root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapshotRoot {
    pub snapshot_generation: u64,
    pub source_reference: DatasetRootRef,
}

impl SnapshotRoot {
    pub fn new(snapshot_generation: u64, source_reference: DatasetRootRef) -> Result<Self> {
        if snapshot_generation == 0 || source_reference.semantic_generation == 0 {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot or source generation is zero",
            ));
        }
        if source_reference.kind == DatasetRootKind::Snapshot {
            return Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source root cannot itself be a snapshot",
            ));
        }
        Ok(Self {
            snapshot_generation,
            source_reference,
        })
    }

    #[must_use]
    pub fn encode(self) -> Vec<u8> {
        encode_snapshot_root(&self)
    }
}

struct VolumeSnapshotCreatePlan {
    next: CanonicalPoolRoot,
    snapshot: (ObjectKey, Vec<u8>),
    source: (ObjectKey, Vec<u8>),
    summary: VolumeSnapshotSummary,
}

#[derive(Clone, Debug)]
struct VolumeMapNode {
    level: u8,
    children: BTreeMap<u8, ImmutableObjectRef>,
    // Only the bottom radix node can mark a reference as a span list.
}

/// Pool-backed named volume using immutable block spans and radix-map objects.
///
/// Writes remain private to this handle until `flush`. A flush writes new
/// payloads and copy-on-write map nodes, syncs them, then publishes
/// one new volume root through the canonical Pool root.
pub struct PoolVolume {
    dataset_id: DatasetId,
    committed_reference: DatasetRootRef,
    root: VolumeRoot,
    dirty_ranges: BTreeMap<u64, volume_ranges::DirtyLeaf>,
    // Dropped after the private data, not after its first preparation.
    dirty_window: DirtyWindow,
    range_append_bytes: u64,
    staged_discard: bool,
    export_pin: Option<VolumeExportPin>,
    read_pin: VolumeReadPin,
    claim: PayloadClaim,
}

struct VolumeLeafEdit<'a> {
    index: u64,
    fresh: volume_ranges::DirtyLeaf,
    changes: Vec<(u16, bool, Option<&'a [u8]>)>,
    edited: bool,
}

struct AdmittedVolumeEdit<'a> {
    leaves: Vec<VolumeLeafEdit<'a>>,
    retained: u64,
    append_bytes: u64,
    staged_discard: bool,
}

struct VolumeLeafChanges<'a> {
    blocks: Vec<(u16, bool, Option<&'a [u8]>)>,
    before: (usize, usize),
    after: (usize, usize),
    // Counts fit the leaf's u16 block index space.
    base_spans: u16,
    peak_edits: u16,
    hole_spans: [Option<usize>; 2],
}

/// A speculative write plan. The exclusive borrow keeps the private map
/// fixed until live authority and capacity are checked, or the plan is dropped.
#[must_use]
pub struct PlannedLocalVolumeEdit<'volume, 'data> {
    volume: &'volume mut PoolVolume,
    start_block: u64,
    operation: VolumeEdit<'data>,
    planned: Option<PrivateVolumeChanges<'data>>,
    refused_claim: Option<u64>,
}

type PrivateVolumeChanges<'a> = Vec<(u64, VolumeLeafChanges<'a>, Option<volume_ranges::DirtyLeaf>)>;

/// Authenticated span bytes or holes, tied to the exclusive request borrow.
#[must_use]
pub struct CapturedLocalVolumeEdit<'volume, 'data> {
    write: PlannedLocalVolumeEdit<'volume, 'data>,
    leaves: Vec<(VolumeLeafRange, Option<Vec<u8>>)>,
}

/// A bounded edit either keeps the guarded path or pins the current raw window on each required member.
pub enum LocalVolumeLeafAdmission<'volume, 'data> {
    Guarded(PlannedLocalVolumeEdit<'volume, 'data>),
    Pinned(PinnedLocalVolumeLeaves<'volume, 'data>),
}

pub struct PinnedLocalVolumeLeaves<'volume, 'data> {
    write: PlannedLocalVolumeEdit<'volume, 'data>,
    ranges: [Option<VolumeLeafRange>; 2],
    read: PinnedVolumeLeafPaths,
}

enum PinnedVolumeLeafPaths {
    Singleton(PreparedMemberNodeWalk),
    Mirror(PreparedMirrorMapPair),
}

pub struct VerifiedLocalVolumeLeaves<'volume, 'data> {
    write: PlannedLocalVolumeEdit<'volume, 'data>,
    verified: Option<VerifiedVolumeEdit<'data>>,
}

enum VerifiedVolumeEdit<'data> {
    Singleton(VerifiedVolumeEditPath<'data, ObservedMemberNode>),
    Mirror(Box<VerifiedVolumeEditPath<'data, ObservedMirrorMapNode>>),
}

struct VerifiedVolumeEditPath<'data, N> {
    root: N,
    branches: [Option<N>; PreparedMemberNodeWalk::MAX_TWO_PATH_INTERIOR],
    leaves: [Option<VerifiedVolumeLeaf<'data, N>>; 2],
}

struct VerifiedVolumeLeaf<'data, N> {
    birth: Option<N>,
    entry: (u64, VolumeLeafChanges<'data>, Option<volume_ranges::DirtyLeaf>),
}

impl<'volume, 'data> PinnedLocalVolumeLeaves<'volume, 'data> {
    pub fn read(self) -> VerifiedLocalVolumeLeaves<'volume, 'data> {
        self.read_with_release(|| {})
    }

    /// Notify the caller after the member walk drops its pin, including a
    /// declined observation. Leaf decoding uses only the owned result.
    pub fn read_with_release(self, released: impl FnOnce()) -> VerifiedLocalVolumeLeaves<'volume, 'data> {
        let Self { write, ranges, read } = self;
        let select = |bytes: &[u8], level, slots: [bool; 2], _| {
            let node = volume_map_wire::Node::decode(bytes).ok()?;
            if node.level != level { return None; }
            let mut references = [None, None];
            for (digit, reference) in node.children() {
                for ((range, active), slot) in ranges.iter().zip(slots).zip(&mut references) {
                    if active && range.as_ref().is_some_and(|range| volume_map_digit(range.index, level) == digit) {
                        *slot = Some((ObjectKey::from_bytes32(reference.key), reference.digest));
                    }
                }
            }
            Some(references)
        };
        let level = write.volume.root.geometry.map_level();
        let verified = match read {
            PinnedVolumeLeafPaths::Singleton(walk) => {
                let path = walk.read_two_paths(level, select);
                released();
                path.and_then(|path| decode_volume_edit_path(path, ranges, &write.operation))
                    .map(VerifiedVolumeEdit::Singleton)
            }
            PinnedVolumeLeafPaths::Mirror(walks) => {
                let [path, _] = walks.read(|_, walk| walk.read_two_paths(level, select));
                released();
                path.and_then(|path| decode_volume_edit_path(path, ranges, &write.operation))
                    .map(|path| VerifiedVolumeEdit::Mirror(Box::new(path)))
            }
        };
        VerifiedLocalVolumeLeaves { write, verified }
    }
}

fn decode_volume_edit_path<'data, N>(
    (root, branches, children): ObservedTwoPaths<N>, ranges: [Option<VolumeLeafRange>; 2],
    operation: &VolumeEdit<'data>,
) -> Option<VerifiedVolumeEditPath<'data, N>> {
    let mut leaves = [None, None];
    for ((range, child), slot) in ranges.into_iter().zip(children).zip(&mut leaves) {
        let Some(range) = range else { continue; };
        let (birth, bytes) = child.unzip();
        let leaf = decode_fresh_volume_leaf(bytes).ok()?;
        let changes = plan_volume_leaf_changes(&leaf, range.start, range.count, range.consumed, operation);
        *slot = Some(VerifiedVolumeLeaf { birth, entry: (range.index, changes, Some(leaf)) });
    }
    Some(VerifiedVolumeEditPath { root, branches, leaves })
}

impl<'data, N> VerifiedVolumeEditPath<'data, N> {
    fn live_leaves(self, current: impl Fn(&N) -> bool) -> Option<[Option<VerifiedVolumeLeaf<'data, N>>; 2]> {
        (current(&self.root) && self.branches.iter().flatten().all(&current)
            && self.leaves.iter().flatten().all(|leaf| leaf.birth.as_ref().is_none_or(&current)))
            .then_some(self.leaves)
    }

    fn install(self, write: &mut PlannedLocalVolumeEdit<'_, 'data>, current: impl Fn(&N) -> bool) {
        if let Some(leaves) = self.live_leaves(current) {
            let planned = write.planned.get_or_insert_with(Vec::new);
            planned.extend(leaves.into_iter().flatten().map(|leaf| leaf.entry));
            planned.sort_unstable_by_key(|entry| entry.0);
        }
    }
}

impl<'volume, 'data> VerifiedLocalVolumeLeaves<'volume, 'data> {
    /// The pins covered I/O only. If any birth changed, discard all fresh observations.
    pub fn finish(self, runtime: &PoolRuntime) -> Result<PlannedLocalVolumeEdit<'volume, 'data>> {
        let Self { mut write, verified } = self;
        write.volume.check_flush_predecessor(runtime, false)?;
        let pool = runtime.pool();
        match verified {
            Some(VerifiedVolumeEdit::Singleton(path)) => path.install(&mut write, |node| node.is_current(pool)),
            Some(VerifiedVolumeEdit::Mirror(path)) => path.install(&mut write, |node| node.is_current(pool)),
            None => {}
        }
        Ok(write)
    }

    #[cfg(test)]
    fn singleton_path(&self) -> &VerifiedVolumeEditPath<'data, ObservedMemberNode> {
        let Some(VerifiedVolumeEdit::Singleton(path)) = &self.verified else { panic!("expected a verified singleton path"); };
        path
    }
}

struct VolumeLeafRange {
    index: u64,
    start: u16,
    consumed: usize,
    count: usize,
}

impl<'volume, 'data> CapturedLocalVolumeEdit<'volume, 'data> {
    pub fn prepare(self) -> Result<PlannedLocalVolumeEdit<'volume, 'data>> {
        let Self { mut write, leaves } = self;
        let mut planned = write.planned.take().unwrap_or_default();
        for (range, bytes) in leaves {
            let leaf = decode_fresh_volume_leaf(bytes)?;
            let changes = plan_volume_leaf_changes(
                &leaf, range.start, range.count, range.consumed, &write.operation,
            );
            planned.push((range.index, changes, Some(leaf)));
        }
        planned.sort_unstable_by_key(|entry| entry.0);
        write.planned = Some(planned);
        Ok(write)
    }
}

#[derive(Clone, Copy)]
enum VolumeEdit<'a> {
    Data(ClassifiedVolumeWrite<'a>),
    Zero { count: u64, preserve_mappings: bool, bounded: bool },
}

impl VolumeEdit<'_> {
    fn bounded_block_count(&self) -> Option<u64> {
        match self {
            Self::Data(data) => data.nonzero.map(|_| (data.payload.len() / volume_ranges::BLOCK) as u64),
            Self::Zero { count, bounded: true, .. } => Some(*count),
            Self::Zero { .. } => None,
        }
    }
}

fn plan_volume_leaf_changes<'a>(
    source: &volume_ranges::DirtyLeaf,
    start: u16,
    count: usize,
    consumed_blocks: usize,
    operation: &VolumeEdit<'a>,
) -> VolumeLeafChanges<'a> {
    static ZERO_BLOCK: [u8; volume_ranges::BLOCK] = [0; volume_ranges::BLOCK];
    let previous_edits = source.edits.len();
    let previous_payloads = source.edits.values().filter(|v| v.is_some()).count();
    let mut edits = previous_edits;
    let mut peak = edits;
    let mut payloads = previous_payloads;
    let mut blocks = Vec::with_capacity(count);
    for i in 0..count {
        let block = start + i as u16;
        let prev = source.edits.get(&block);
        let bytes = match operation {
            VolumeEdit::Data(data) => data
                .block((consumed_blocks + i) * volume_ranges::BLOCK)
                .or_else(|| {
                    (data.preserve_mapped_zeroes
                        && prev.map_or_else(|| source.contains_base(block), Option::is_some))
                    .then_some(&ZERO_BLOCK[..])
                }),
            VolumeEdit::Zero { preserve_mappings: true, .. }
                if prev.map_or_else(|| source.contains_base(block), Option::is_some) =>
            {
                Some(&ZERO_BLOCK[..])
            }
            VolumeEdit::Zero { .. } => None,
        };
        let keep = bytes.is_some() || source.contains_base(block);
        edits = edits - usize::from(prev.is_some()) + usize::from(keep);
        peak = peak.max(edits);
        payloads = payloads - usize::from(prev.is_some_and(Option::is_some))
            + usize::from(bytes.is_some());
        blocks.push((block, keep, bytes));
    }
    let before_holes = (previous_edits != 0 && previous_payloads == 0)
        .then(|| volume_ranges::surviving_slices(&source.base, source.edits.keys().copied()));
    let after_holes = (edits != 0 && payloads == 0).then(|| {
        let stop = start + count as u16;
        let holes = source.edits.range(..start).map(|(&block, _)| block)
            .chain(blocks.iter().filter_map(|&(block, keep, _)| keep.then_some(block)))
            .chain(source.edits.range(stop..).map(|(&block, _)| block));
        volume_ranges::surviving_slices(&source.base, holes)
    });
    VolumeLeafChanges {
        blocks,
        before: (previous_edits, previous_payloads),
        after: (edits, payloads),
        base_spans: source.base.len() as u16,
        peak_edits: peak as u16,
        hole_spans: [before_holes, after_holes],
    }
}

impl<'volume, 'data> PlannedLocalVolumeEdit<'volume, 'data> {
    fn fresh_leaf_ranges(&self) -> impl Iterator<Item = VolumeLeafRange> + '_ {
        let ranges = self.operation.bounded_block_count()
            .filter(|_| self.volume.root.map_root.is_some())
            .and_then(|count| self.volume.bounded_leaf_ranges(self.start_block, count));
        ranges.into_iter().flatten().filter(|range| range.count != 0
            && !self.planned.as_ref().is_some_and(|entries| entries.iter().any(|p| p.0 == range.index)))
    }

    #[must_use]
    pub fn can_capture_fresh_leaves(&self) -> bool {
        self.fresh_leaf_ranges().next().is_some()
    }

    #[cfg(target_os = "linux")]
    pub fn can_stage_file_sibling(&self) -> bool {
        matches!(self.operation, VolumeEdit::Data(write)
            if self.volume.hosted_write_can_prepare_private(self.start_block, write.payload.len()))
            && self.operation.bounded_block_count().is_some()
    }

    /// One pre-effect admission under the same Pool owner. A false result
    /// returns the original edit to ordinary admission with every planned
    /// leaf, input and credit intact. No physical I/O is legal here.
    #[cfg(target_os = "linux")]
    pub fn stage_file_sibling<G>(&mut self, guard: G, runtime: impl FnOnce(&G) -> &PoolRuntime)
        -> Result<bool>
    {
        let owner = runtime(&guard);
        if !owner.private_volume_window() || self.volume.export_pin.is_none()
            || self.volume.root.geometry.block_size_bytes as usize != volume_ranges::BLOCK
        { return Ok(false); }
        let VolumeEdit::Data(write) = self.operation else { return Ok(false); };
        // An edit that still needs a leaf read belongs to ordinary
        // admission. Do not ask a parked selector for a fresh read or
        // convert this clean handback into a terminal busy error.
        if !self.can_stage_file_sibling() { return Ok(false); }
        self.volume.check_hosted_write(owner, self.start_block, write.payload.len())?;
        let offset = self.start_block.checked_mul(volume_ranges::BLOCK as u64).ok_or(PoolRuntimeError::Bounds)?;
        let admitted = match self.volume.admit_edit(owner, offset, write.payload.len(), self.operation, None, &mut None) {
            Err(error) if error.is_volume_selector_busy() => return Ok(false),
            other => other?,
        };
        drop(guard);
        self.volume.apply_admitted_edit(admitted);
        Ok(true)
    }

    /// Pin bounded fresh leaves before dropping the owner. Standalone
    /// callers must have open checkpoint admission and rejoin it after I/O.
    pub fn pin_fresh_leaves(self, runtime: &PoolRuntime) -> Result<LocalVolumeLeafAdmission<'volume, 'data>> {
        let plan = (|| -> Result<_> {
            let level = self.volume.root.geometry.map_level();
            if level > PreparedMemberNodeWalk::MAX_PATH_LEVEL {
                return Ok(None);
            }
            let mut fresh = self.fresh_leaf_ranges();
            let Some(first) = fresh.next() else { return Ok(None); };
            let second = fresh.next();
            self.volume.check_flush_predecessor(runtime, false)?;
            let map = self.volume.root.map_root.expect("fresh leaf has committed map");
            let pool = runtime.pool();
            let pin = if runtime.can_protect_coupled_raw_root() && !runtime.can_protect_ordinary_root() {
                pool.prepare_mirror_map_pair([Some((map.object_key, map.digest)), None])?.map(PinnedVolumeLeafPaths::Mirror)
            } else {
                pool.prepare_published_member_node_walk(map.object_key, map.digest)?.map(PinnedVolumeLeafPaths::Singleton)
            };
            Ok(pin.map(|read| ([Some(first), second], read)))
        })()?;
        Ok(match plan {
            Some((ranges, read)) => LocalVolumeLeafAdmission::Pinned(PinnedLocalVolumeLeaves {
                write: self,
                ranges,
                read,
            }),
            None => LocalVolumeLeafAdmission::Guarded(self),
        })
    }

    pub fn capture_fresh_leaves(
        self,
        runtime: &PoolRuntime,
    ) -> Result<CapturedLocalVolumeEdit<'volume, 'data>> {
        let leaves = {
            let mut ranges = self.fresh_leaf_ranges().peekable();
            if ranges.peek().is_none() {
                return Err(PoolRuntimeError::InvalidVolume("write requires bounded fresh leaves"));
            }
            self.volume.check_flush_predecessor(runtime, false)?;
            let first = ranges.next().expect("bounded fresh leaf");
            let pool = runtime.pool();
            let root = self.volume.root.map_root;
            let level = self.volume.root.geometry.map_level();
            let load = |reference: Option<ImmutableObjectRef>| {
                let bytes = reference.map(|reference| load_immutable_ref(pool, reference)).transpose()?;
                if bytes.as_ref().is_some_and(|bytes| {
                    bytes.len() as u64 > volume_ranges::encoded_len(u64::from(volume_ranges::BLOCKS))
                }) {
                    return Err(PoolRuntimeError::InvalidVolume("bad sparse volume leaf length"));
                }
                Ok(bytes)
            };
            if let Some(second) = ranges.next() {
                let [left, right] = lookup_volume_map_pair(pool, root, level, [first.index, second.index])?;
                vec![(first, load(left)?), (second, load(right)?)]
            } else {
                let reference = lookup_volume_map(pool, root, level, first.index)?;
                vec![(first, load(reference)?)]
            }
        };
        Ok(CapturedLocalVolumeEdit {
            write: self,
            leaves,
        })
    }

    fn admit(&mut self, runtime: &PoolRuntime) -> Result<Option<AdmittedVolumeEdit<'data>>> {
        self.refused_claim = None;
        if self
            .planned
            .as_ref()
            .is_some_and(|p| p.iter().any(|entry| entry.2.is_some()))
        {
            self.volume.check_flush_predecessor(runtime, false)?;
        }
        // A retry after relocation must load the guarded predecessor anew.
        let planned = self.planned.take();
        match self.operation {
            VolumeEdit::Data(write) => self
                .volume
                .admit_write(runtime, self.start_block, write, planned, &mut self.refused_claim)
                .map(Some),
            VolumeEdit::Zero {
                count,
                preserve_mappings,
                ..
            } => {
                self.volume
                    .admit_zero(runtime, self.start_block, count, preserve_mappings, planned, &mut self.refused_claim)
            }
        }
    }

    /// Before pinning fresh leaves, return the earlier requests for a
    /// guarded flush if admitting this one could strand a file grant.
    /// A caller must finish that flush before continuing the edit.
    pub fn mounted_prefix_for_writeback(&mut self, runtime: &PoolRuntime) -> Option<&mut PoolVolume> {
        // The first file reservation can arrive after the last block write.
        // Bound the dirty map now; only background polling needs a live grant.
        if !self.volume.has_bounded_flush_leaves() || !runtime.may_drain_mounted_volume() {
            return None;
        }
        let count = self.operation.bounded_block_count()?;
        let ranges = self.volume.bounded_leaf_ranges(self.start_block, count)?;
        let level = self.volume.root.geometry.map_level();
        let counts = self.volume.dirty_ranges.iter().map(|(index, leaf)| {
            self.planned.iter().flatten().find(|(key, _, _)| key == index)
                .map_or(leaf.edits.len(), |(_, changes, _)| changes.after.0)
        });
        // A fresh mapping is not authenticated yet. Charge all its blocks
        // and a full path even if some ancestors turn out to be shared.
        let mut fresh_paths = 0;
        let fresh = ranges.iter().filter_map(|range| {
            if range.count == 0 || self.volume.dirty_ranges.contains_key(&range.index) {
                return None;
            }
            fresh_paths += usize::from(level);
            Some(range.count)
        });
        if PoolVolume::guarded_counts_fit(counts.chain(fresh))
            && (level <= 1 || PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS
                .checked_sub(fresh_paths)
                .is_some_and(|budget| self.volume.local_flush_map_fits_budget(level, budget)))
        {
            return None;
        }
        if !runtime.pool.has_complete_raw_protection_mirror()
            || !self.volume.local_flush_map_fits(level) || !self.volume.fits_guarded_volume_graph()
        {
            return None;
        }
        // A cancelled dirty write may now require a committed tombstone.
        // Reauthenticate the entire request against the selected map.
        self.planned = None;
        Some(self.volume)
    }

    /// A clean mounted refusal may ask for a larger raw window without
    /// converting a file grant. The caller must retry ordinary admission.
    pub fn make_mounted_volume_grant_room(&self, runtime: &mut PoolRuntime) -> Result<bool> {
        if !runtime.mounted_volume_grant_checkpoint_eligible() { return Ok(false); }
        self.make_volume_claim_room(runtime)
    }

    /// At a clean singleton discard refusal, ask the existing checkpoint for
    /// this exact demand even if the ordinary attempt at this frontier was
    /// spent. Neither publishing the edit nor borrowing from Data is allowed.
    pub fn make_volume_discard_room(&self, runtime: &mut PoolRuntime) -> Result<bool> {
        if !runtime.has_quiescent_raw_singleton_without_file_grants() || !self.can_prepare_volume_discard_room()
        {
            return Ok(false);
        }
        self.make_volume_claim_room(runtime)
    }

    pub fn can_prepare_volume_discard_room(&self) -> bool {
        self.refused_claim.is_some()
            && matches!(self.operation, VolumeEdit::Zero { preserve_mappings: false, bounded: true, .. })
    }

    fn make_volume_claim_room(&self, runtime: &mut PoolRuntime) -> Result<bool> {
        let Some(claim) = self.refused_claim else { return Ok(false); };
        runtime.ensure_writable_owner("prepare volume admission")?;
        let floor = runtime.volume_write_file_floor()?;
        let Some(demand) = floor.checked_add(claim) else { return Ok(false); };
        let select = (|| {
            if volume_retirement::checkpoint_for_volume_claim(runtime, demand, self.can_prepare_volume_discard_room())? {
                return Ok(true);
            }
            runtime.pool.make_raw_grant_append_room(demand).map_err(Into::into)
        })();
        match select {
            Err(PoolRuntimeError::Store(error)) if runtime.publication_requires_reopen() => {
                Err(PoolRuntimeError::PublicationOutcomeUncertain(error))
            }
            result => result,
        }
    }

    /// Attempt admission under the standalone owner. A clean capacity
    /// refusal can retry the operation after the owner turns its checkpoint.
    pub fn stage_under_owner(&mut self, runtime: &PoolRuntime) -> Result<()> {
        if let Some(edit) = self.admit(runtime)? {
            self.volume.apply_admitted_edit(edit);
        }
        Ok(())
    }

    /// Keep the export exclusively borrowed and release the Pool owner
    /// before copying the admitted bytes into the private map.
    pub fn write_releasing_owner<G>(
        mut self,
        guard: G,
        runtime: impl FnOnce(&G) -> &PoolRuntime,
    ) -> Result<()> {
        self.stage_releasing_owner(guard, runtime).map_err(|(_, error)| error)
    }

    /// Return the owner only on refusal, so standalone can run its existing
    /// checkpoint turn without keeping the owner across a successful copy.
    pub fn stage_releasing_owner<G>(
        &mut self,
        guard: G,
        runtime: impl FnOnce(&G) -> &PoolRuntime,
    ) -> std::result::Result<(), (G, PoolRuntimeError)> {
        let edit = match self.admit(runtime(&guard)) {
            Ok(edit) => edit,
            Err(error) => return Err((guard, error)),
        };
        drop(guard);
        if let Some(edit) = edit {
            self.volume.apply_admitted_edit(edit);
        }
        Ok(())
    }
}

/// A borrowed write with optional zero detection done before Pool entry.
/// This grants no authority and reserves no capacity.
#[derive(Clone, Copy)]
pub struct ClassifiedVolumeWrite<'a> {
    payload: &'a [u8],
    nonzero: Option<[u64; 4]>,
    preserve_mapped_zeroes: bool,
}

impl<'a> ClassifiedVolumeWrite<'a> {
    const SMALL_BLOCKS: usize = u64::BITS as usize;
    const STANDALONE_BLOCKS: usize = 4 * Self::SMALL_BLOCKS;

    pub fn classify(payload: &'a [u8]) -> Self {
        Self::classify_bounded(payload, Self::SMALL_BLOCKS)
    }

    pub fn classify_bounded_local(payload: &'a [u8]) -> Self {
        Self::classify_bounded(payload, Self::STANDALONE_BLOCKS)
    }

    fn classify_bounded(payload: &'a [u8], limit: usize) -> Self {
        use volume_ranges::BLOCK;
        let nonzero = (payload.len() <= limit * BLOCK && payload.len() % BLOCK == 0).then(|| {
            let mut masks = [0; 4];
            for (index, bytes) in payload.chunks_exact(BLOCK).enumerate() {
                masks[index / Self::SMALL_BLOCKS] |= u64::from(volume_block_has_data(bytes))
                    << (index % Self::SMALL_BLOCKS);
            }
            masks
        });
        Self { payload, nonzero, preserve_mapped_zeroes: false }
    }

    fn block(&self, at: usize) -> Option<&'a [u8]> {
        use volume_ranges::BLOCK;
        let bytes = &self.payload[at..at + BLOCK];
        let index = at / BLOCK;
        let has_data = match self.nonzero {
            Some(masks) => masks[index / Self::SMALL_BLOCKS] & (1u64 << (index % Self::SMALL_BLOCKS)) != 0,
            None => volume_block_has_data(bytes),
        };
        has_data.then_some(bytes)
    }
}

fn volume_block_has_data(bytes: &[u8]) -> bool {
    bytes.iter().any(|&v| v != 0)
}

/// Up to two verified volume allocations chosen under the Pool owner. The borrow
/// retains the export and its logical root, and the plan pins its raw bytes.
#[must_use]
pub struct PreparedLocalVolumeRead<'a> {
    _volume: &'a PoolVolume,
    deferred_range_receipt: bool,
    overlay: Option<(u64, usize)>,
    read: VolumeReadPlan,
}

/// A checked local block result, either finished or pinned for I/O.
pub enum LocalExportBlockRead<'a> {
    Detached(PreparedLocalVolumeRead<'a>),
    Complete(Vec<u8>),
}

/// The export borrow fixes its root and dirty overlay. Raw pins survive
/// only through the fresh map read, not the next owner admission.
#[must_use]
pub struct PreparedVolumeMapRead<'a> {
    volume: &'a PoolVolume,
    chunk: u64,
    second_chunk: Option<u64>,
    level: u8,
    within: usize,
    len: usize,
    read: PinnedVolumeLeafPaths,
}

#[must_use]
pub struct ResolvedVolumeMapRead<'a> {
    volume: &'a PoolVolume,
    chunk: u64,
    within: usize,
    len: usize,
    path: ResolvedVolumePath,
}

enum ResolvedVolumePath {
    Singleton(ResolvedVolumeLeaves<ObservedMemberNode>),
    Mirror(Box<ResolvedVolumeLeaves<ObservedMirrorMapNode>>),
}

struct ResolvedVolumeLeaves<N> {
    map: N,
    interior: [Option<N>; PreparedMemberNodeWalk::MAX_TWO_PATH_INTERIOR],
    leaves: [Option<(N, Vec<volume_ranges::Span>)>; 2],
}

impl<N> ResolvedVolumeLeaves<N> {
    fn decode((map, interior, observed): ObservedTwoPaths<N>) -> Option<Self> {
        let mut leaves = [None, None];
        for (leaf, observed) in leaves.iter_mut().zip(observed) {
            if let Some((birth, bytes)) = observed {
                *leaf = Some((birth, volume_ranges::decode(&bytes).ok()?));
            }
        }
        Some(Self { map, interior, leaves })
    }

    fn is_current(&self, current: impl Fn(&N) -> bool) -> bool {
        current(&self.map) && self.interior.iter().flatten().all(&current)
            && self.leaves.iter().flatten().all(|(node, _)| current(node))
    }
}

impl<'a> PreparedVolumeMapRead<'a> {
    pub fn read(self) -> Option<ResolvedVolumeMapRead<'a>> {
        self.read_with_release(|| {})
    }

    /// Signal the pin release before decoding the owned span leaf.
    pub fn read_with_release(self, released: impl FnOnce()) -> Option<ResolvedVolumeMapRead<'a>> {
        let Self { volume, chunk, second_chunk, level, within, len, read } = self;
        let select = |bytes: &[u8], level, chunk| {
            let child = select_volume_map_child(bytes, level, volume_map_digit(chunk, level)).ok()?;
            Some(child.map(|child| (child.object_key, child.digest)))
        };
        let chunks = [Some(chunk), second_chunk];
        let choose = |bytes: &[u8], level, active: [bool; 2], _| {
            let mut children = [None; 2];
            for ((child, chunk), active) in children.iter_mut().zip(chunks).zip(active) {
                if let Some(chunk) = chunk.filter(|_| active) {
                    *child = select(bytes, level, chunk)?;
                }
            }
            Some(children)
        };
        let path = match read {
            PinnedVolumeLeafPaths::Singleton(read) => {
                let observed = if level == 0 && second_chunk.is_none() {
                    read.read(|bytes| select(bytes, 0, chunk))
                        .map(|(root, leaf)| (root, std::array::from_fn(|_| None), [leaf, None]))
                } else {
                    read.read_two_paths(level, choose)
                };
                released();
                ResolvedVolumePath::Singleton(ResolvedVolumeLeaves::decode(observed?)?)
            }
            PinnedVolumeLeafPaths::Mirror(read) => {
                let [observed, _] = read.read(|_, walk| walk.read_two_paths(level, choose));
                released();
                ResolvedVolumePath::Mirror(Box::new(ResolvedVolumeLeaves::decode(observed?)?))
            }
        };
        Some(ResolvedVolumeMapRead { volume, chunk, within, len, path })
    }
}

impl<'a> ResolvedVolumeMapRead<'a> {
    #[cfg(test)]
    fn singleton_path(&self) -> &ResolvedVolumeLeaves<ObservedMemberNode> {
        let ResolvedVolumePath::Singleton(path) = &self.path else { panic!("expected a verified singleton path"); };
        path
    }

    /// Finish an all-hole singleton read without admitting another media stage.
    #[must_use]
    pub fn current_hole_len(&self, runtime: &PoolRuntime) -> Option<usize> {
        let ResolvedVolumePath::Singleton(path) = &self.path else { return None; };
        let first_len = self.len.min(VOLUME_CHUNK_SIZE - self.within);
        let right_len = self.len - first_len;
        let has_data = |leaf: &Option<(ObservedMemberNode, Vec<volume_ranges::Span>)>, start, end| {
            leaf.as_ref().is_some_and(|(_, spans)| !overlapping_volume_spans(spans, start, end).is_empty())
        };
        if has_data(&path.leaves[0], self.within, self.within + first_len)
            || (right_len != 0 && has_data(&path.leaves[1], 0, right_len))
            || self.volume.claim.check_owner(runtime, self.volume.dataset_id).is_err()
            || runtime.publication_requires_reopen()
            || runtime.dataset_root(self.volume.dataset_id) != Some(self.volume.committed_reference)
            || !path.is_current(|node| node.is_current(runtime.pool()))
        {
            return None;
        }
        Some(self.len)
    }

    /// No pin remains. Recheck the same import and exact current frame
    /// identities before using verified spans or verified absence.
    pub fn finish(
        self, runtime: &PoolRuntime, defer_pair_receipt: bool,
    ) -> Result<Option<LocalExportBlockRead<'a>>> {
        self.volume.claim.check_owner(runtime, self.volume.dataset_id)?;
        let pool = runtime.pool();
        if pool.mutation_requires_reopen() {
            return Ok(None);
        }
        let first_len = self.len.min(VOLUME_CHUNK_SIZE - self.within);
        let [left, right] = match self.path {
            ResolvedVolumePath::Singleton(path) => {
                if !path.is_current(|node| node.is_current(pool)) {
                    return Ok(None);
                }
                path.leaves
            }
            ResolvedVolumePath::Mirror(path) => {
                if runtime.publication_requires_reopen()
                    || runtime.dataset_root(self.volume.dataset_id) != Some(self.volume.committed_reference)
                    || !path.is_current(|node| node.is_current(pool))
                {
                    return Ok(None);
                }
                let [left, right] = &path.leaves;
                let left_spans = left.as_ref().map_or(&[][..], |(_, spans)| {
                    overlapping_volume_spans(spans, self.within, self.within + first_len)
                });
                let right_spans = right.as_ref().map_or(&[][..], |(_, spans)| {
                    overlapping_volume_spans(spans, 0, self.len - first_len)
                });
                let range = self.within..self.within + self.len;
                let read = match (left_spans, right_spans) {
                    ([span], []) => prepare_mirror_span(pool, span, 0, range),
                    ([], [span]) => prepare_mirror_span(pool, span, VOLUME_CHUNK_SIZE, range),
                    ([a, b], []) if first_len == self.len => {
                        prepare_mirror_span_pair(pool, [a, b], 0, range)
                    }
                    ([a], [b]) => {
                        prepare_mirror_span_pair(pool, [a, b], VOLUME_CHUNK_SIZE, range)
                    }
                    _ => None,
                };
                if let Some(mut read) = read {
                    if !defer_pair_receipt && self.len == first_len {
                        if let (VolumeAllocationRead::Mirror(_, repeat), VolumeReadOutput::Range {
                            second: None, padding: None, ..
                        }) = (&mut read.plan, &read.output) {
                            // Reuse the path box, not the decoded rows or any media bytes.
                            let mut path = path;
                            if let Some((_, spans)) = &mut path.leaves[0] {
                                *spans = Vec::new();
                            }
                            *repeat = Some((self.chunk, self.within, path));
                        }
                    }
                    return Ok(Some(LocalExportBlockRead::Detached(PreparedLocalVolumeRead {
                        _volume: self.volume, deferred_range_receipt: false, overlay: None, read,
                    })));
                }
                let mut bytes = vec![0; self.len];
                let (prefix, suffix) = bytes.split_at_mut(first_len);
                if let Some((_, spans)) = left {
                    read_volume_spans(pool, spans, self.within, prefix)?;
                }
                if let Some((_, spans)) = right {
                    read_volume_spans(pool, spans, 0, suffix)?;
                }
                return Ok(Some(LocalExportBlockRead::Complete(bytes)));
            }
        };
        let large = self.len > volume_ranges::PAYLOAD_BLOCKS * volume_ranges::BLOCK;
        if first_len != self.len {
            let right_len = self.len - first_len;
            if !large {
                let read = match (&left, &right) {
                    (Some((_, left)), Some((_, right))) => self.volume.prepare_two_leaf_payload(
                        pool, self.within, right_len, [left, right], defer_pair_receipt,
                    )?,
                    (Some((_, left)), None) if defer_pair_receipt => self.volume.prepare_single_padded_payload(
                        pool, left, self.within, first_len, ReadPadding { before: 0, after: right_len },
                    )?,
                    (None, Some((_, right))) if defer_pair_receipt => self.volume.prepare_single_padded_payload(
                        pool, right, 0, right_len, ReadPadding { before: first_len, after: 0 },
                    )?,
                    _ => None,
                };
                if read.is_some() || !defer_pair_receipt {
                    return Ok(read.map(LocalExportBlockRead::Detached));
                }
            }
            if !defer_pair_receipt { return Ok(None); }
            let left = left.as_ref().map_or(&[][..], |(_, spans)| {
                overlapping_volume_spans(spans, self.within, VOLUME_CHUNK_SIZE)
            });
            let right = right.as_ref().map_or(&[][..], |(_, spans)| {
                overlapping_volume_spans(spans, 0, right_len)
            });
            if left.is_empty() && right.is_empty() {
                return Ok(Some(LocalExportBlockRead::Complete(vec![0; self.len])));
            }
            let range = self.within..self.within + self.len;
            let read = match (left, right) {
                ([left], [right]) => self.volume.prepare_padded_pair(
                    pool, range, [left, right], [0, VOLUME_CHUNK_SIZE],
                )?,
                ([left, right], []) => self.volume.prepare_padded_pair(
                    pool, range, [left, right], [0; 2],
                )?,
                ([], [left, right]) => self.volume.prepare_padded_pair(
                    pool, range, [left, right], [VOLUME_CHUNK_SIZE; 2],
                )?,
                ([span], []) => self.volume.prepare_padded_span(pool, range, span, 0)?,
                ([], [span]) => self.volume.prepare_padded_span(pool, range, span, VOLUME_CHUNK_SIZE)?,
                _ => self.volume.prepare_scattered_spans(
                    pool, range,
                    left.iter().map(|span| (span, 0))
                        .chain(right.iter().map(|span| (span, VOLUME_CHUNK_SIZE))),
                )?,
            };
            return Ok(read.map(LocalExportBlockRead::Detached));
        }
        let Some((_, spans)) = left else {
            return Ok((!large || defer_pair_receipt)
                .then(|| LocalExportBlockRead::Complete(vec![0; self.len])));
        };
        if defer_pair_receipt {
            if large && overlapping_volume_spans(&spans, self.within, self.within + self.len).is_empty() {
                return Ok(Some(LocalExportBlockRead::Complete(vec![0; self.len])));
            }
            if let Some(read) = self.volume.prepare_mapped_padding(pool, &spans, self.within, self.len)? {
                return Ok(Some(LocalExportBlockRead::Detached(read)));
            }
        }
        // Large replies may only use the bounded padding plan.
        if large {
            return Ok(None);
        }
        self.volume
            .select_clean_export_spans(pool, &spans, self.within, self.len, true, defer_pair_receipt)
            .map(Some)
    }
}

/// A read of an exact clean volume view, kept live by the owned volume
/// handle and independent of later publications on that Pool.
#[must_use]
pub struct PreparedCommittedVolumeRead {
    _volume: PoolVolume,
    read: VolumeReadPlan,
}

pub enum CommittedVolumeBlockRead {
    Detached(PreparedCommittedVolumeRead),
    Complete(Vec<u8>),
    Locked(PoolVolume),
}

#[derive(Clone, Copy)]
enum VolumeScatter {
    // Older pinned plans have a fixed number of slices even when the
    // selected logical interval is a full leaf.
    Immutable,
    #[cfg(target_os = "linux")]
    Hosted,
}

struct VolumeReadPlan {
    plan: VolumeAllocationRead,
    output: VolumeReadOutput,
}

enum VolumeAllocationRead {
    Member(PreparedMemberReads),
    Mirror(Box<PreparedMirrorPayloadRead>, Option<volume_read_turn::RepeatPath>),
    MirrorPair(Box<PreparedMirrorPayloadRead<2>>),
}

impl From<PreparedMemberReads> for VolumeAllocationRead {
    fn from(read: PreparedMemberReads) -> Self {
        Self::Member(read)
    }
}

impl From<PreparedMirrorPayloadRead> for VolumeAllocationRead {
    fn from(read: PreparedMirrorPayloadRead) -> Self {
        Self::Mirror(Box::new(read), None)
    }
}

impl From<PreparedMirrorPayloadRead<2>> for VolumeAllocationRead {
    fn from(read: PreparedMirrorPayloadRead<2>) -> Self {
        Self::MirrorPair(Box::new(read))
    }
}

enum VolumeReadOutput {
    Range {
        first: std::ops::Range<usize>,
        second: Option<(usize, std::ops::Range<usize>)>,
        padding: Option<ReadPadding>,
    },
    Scatter {
        len: usize,
        slices: Vec<VolumeReadSlice>,
    },
}

struct VolumeReadSlice {
    offset: usize,
    source: std::ops::Range<usize>,
    allocation: usize,
}

struct ReadPadding {
    before: usize,
    after: usize,
}

fn overlapping_volume_spans(spans: &[volume_ranges::Span], start: usize, end: usize) -> &[volume_ranges::Span] {
    use volume_ranges::BLOCK;
    let first = spans.partition_point(|span| usize::from(span.end()) * BLOCK <= start);
    let spans = &spans[first..];
    &spans[..spans.partition_point(|span| usize::from(span.start) * BLOCK < end)]
}

fn volume_span_read_binding(span: &volume_ranges::Span) -> Option<(ObjectKey, [u8; 32], u64)> {
    use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
    let len = usize::from(span.object_blocks) * BLOCK;
    (span.pack_page.is_none() && len <= PAYLOAD_BLOCKS * BLOCK)
        .then_some((span.reference.object_key, span.reference.digest, len as u64))
}

// The map observation proves that this is the only intersecting span.
// Verify the full allocation before copying the slice or supplying zeros.
fn prepare_mirror_span(
    pool: &Pool,
    span: &volume_ranges::Span,
    leaf_origin: usize,
    range: std::ops::Range<usize>,
) -> Option<VolumeReadPlan> {
    use volume_ranges::BLOCK;
    let origin = leaf_origin + usize::from(span.start) * BLOCK;
    let start = range.start.max(origin);
    let stop = range.end.min(leaf_origin + usize::from(span.end()) * BLOCK);
    let padding = (start != range.start || stop != range.end).then_some(ReadPadding {
        before: start - range.start,
        after: range.end - stop,
    });
    let (key, digest, len) = volume_span_read_binding(span)?;
    let plan = pool.prepare_mirror_payload_read(key, digest, len).ok().flatten()?;
    let offset = usize::from(span.offset) * BLOCK + start - origin;
    Some(VolumeReadPlan {
        plan: plan.into(),
        output: VolumeReadOutput::Range { first: offset..offset + stop - start, second: None, padding },
    })
}

// Both checked spans intersect the request. Translate the second leaf's
// start before applying the same one-block hole limit as the in-leaf case.
fn prepare_mirror_span_pair(
    pool: &Pool,
    [left, right]: [&volume_ranges::Span; 2],
    right_leaf: usize,
    range: std::ops::Range<usize>,
) -> Option<VolumeReadPlan> {
    use volume_ranges::BLOCK;
    let left_start = usize::from(left.start) * BLOCK;
    let left_end = usize::from(left.end()) * BLOCK;
    let right_start = right_leaf + usize::from(right.start) * BLOCK;
    let right_end = right_leaf + usize::from(right.end()) * BLOCK;
    let gap = right_start.checked_sub(left_end)?;
    if gap > BLOCK {
        return None;
    }
    let start = range.start.max(left_start);
    let stop = range.end.min(right_end);
    let padding = (start != range.start || stop != range.end).then_some(ReadPadding {
        before: start - range.start,
        after: range.end - stop,
    });
    let bindings = [volume_span_read_binding(left)?, volume_span_read_binding(right)?];
    let plan = pool.prepare_mirror_payload_pair(bindings).ok().flatten()?;
    let first = usize::from(left.offset) * BLOCK + start - left_start;
    let second = usize::from(right.offset) * BLOCK;
    Some(VolumeReadPlan {
        plan: plan.into(),
        output: VolumeReadOutput::Range {
            first: first..first + left_end - start,
            second: Some((gap, second..second + stop - right_start)),
            padding,
        },
    })
}

impl PreparedLocalVolumeRead<'_> {
    #[must_use]
    pub fn defers_range_receipt(&self) -> bool {
        self.deferred_range_receipt
    }

    pub fn read(self) -> Result<Option<Vec<u8>>> {
        self.read_with_release(|| {})
    }

    /// Signal the pin release before assembling the verified range.
    pub fn read_with_release(self, released: impl FnOnce()) -> Result<Option<Vec<u8>>> {
        let Some(mut payload) = self.read.read_with_release(Some(self._volume), released)? else { return Ok(None); };
        if let Some((chunk, within)) = self.overlay {
            self._volume.supply_volume_edits(chunk, within, &mut payload);
        }
        Ok(Some(payload))
    }
}

impl PreparedCommittedVolumeRead {
    pub fn read(self) -> Result<Option<Vec<u8>>> {
        self.read.read()
    }
}

fn retain_volume_slice(payload: &mut Vec<u8>, first: &std::ops::Range<usize>) -> Result<()> {
    if first.end > payload.len() {
        return Err(PoolRuntimeError::InvalidVolume(
            "prepared volume read exceeds its authenticated allocation",
        ));
    }
    payload.truncate(first.end);
    payload.drain(..first.start);
    Ok(())
}

impl VolumeReadPlan {
    fn read(self) -> Result<Option<Vec<u8>>> {
        self.read_with_release(None, || {})
    }

    fn read_with_release(self, volume: Option<&PoolVolume>, released: impl FnOnce()) -> Result<Option<Vec<u8>>> {
        let rows = match self.plan {
            VolumeAllocationRead::Member(plan) => plan.read(None),
            VolumeAllocationRead::Mirror(plan, repeat) => {
                if let (Some(volume), Some(path), VolumeReadOutput::Range { first, .. }) = (volume, repeat, &self.output) {
                    let result = volume.park_after_read(plan, path, first.clone());
                    released();
                    return result;
                }
                plan.read().map(|bytes| vec![Ok(bytes)])
            }
            VolumeAllocationRead::MirrorPair(plan) => plan.read().map(|[a, b]| vec![Ok(a), Ok(b)]),
        };
        released();
        let Some(rows) = rows else {
            return Ok(None);
        };
        self.output.assemble(rows)
    }
}

// A single projection for a sequence of verified allocations. A source may
// occur in disjoint pieces; the caller must never retain all the source
// buffers just to permute them into logical offset order.
struct VolumeAssembly {
    slices: std::iter::Peekable<std::vec::IntoIter<VolumeReadSlice>>,
    bytes: Vec<u8>,
}

impl VolumeAssembly {
    fn new(len: usize, mut slices: Vec<VolumeReadSlice>) -> Self {
        // The plan already proved destination slices disjoint. Group by
        // allocation in place, without a second vector of source bindings.
        slices.sort_unstable_by_key(|s| s.allocation);
        Self { slices: slices.into_iter().peekable(), bytes: vec![0; len] }
    }

    fn accept(&mut self, index: usize, row: &[u8]) -> Result<()> {
        let invalid = || PoolRuntimeError::InvalidVolume("prepared volume read exceeds its authenticated allocation");
        if self.slices.peek().is_none_or(|s| s.allocation != index) { return Err(invalid()); }
        while self.slices.peek().is_some_and(|s| s.allocation == index) {
            let slice = self.slices.next().expect("peeked an allocation slice");
            let source = row.get(slice.source).ok_or_else(invalid)?;
            let end = slice.offset.checked_add(source.len()).ok_or_else(invalid)?;
            self.bytes.get_mut(slice.offset..end).ok_or_else(invalid)?.copy_from_slice(source);
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        if self.slices.next().is_some() {
            return Err(PoolRuntimeError::InvalidVolume("missing authenticated volume allocation"));
        }
        Ok(self.bytes)
    }
}

impl VolumeReadOutput {
    fn assemble(self, rows: Vec<std::result::Result<Vec<u8>, StoreError>>) -> Result<Option<Vec<u8>>> {
        self.assemble_verified(rows.into_iter().collect::<std::result::Result<Vec<_>, _>>()?)
    }

    fn assemble_verified(self, rows: Vec<Vec<u8>>) -> Result<Option<Vec<u8>>> {
        let (first, second, padding) = match self {
            VolumeReadOutput::Range { first, second, padding } => (first, second, padding),
            VolumeReadOutput::Scatter { len, slices } => {
                let mut assembly = VolumeAssembly::new(len, slices);
                for (index, row) in rows.into_iter().enumerate() { assembly.accept(index, &row)?; }
                return Ok(Some(assembly.finish()?));
            }
        };
        let mut rows = rows.into_iter();
        let mut payload = rows.next().ok_or(PoolRuntimeError::InvalidVolume("missing first verified volume allocation"))?;
        retain_volume_slice(&mut payload, &first)?;
        if let Some((gap, range)) = second {
            let second = rows.next().ok_or(PoolRuntimeError::InvalidVolume("missing second verified volume allocation"))?;
            let bytes = second.get(range).ok_or(PoolRuntimeError::InvalidVolume(
                "prepared volume read exceeds its authenticated allocation",
            ))?;
            payload.resize(payload.len() + gap, 0);
            payload.extend_from_slice(bytes);
        }
        if let Some(ReadPadding { before, after }) = padding {
            let size = payload.len();
            payload.resize(size + before + after, 0);
            if before != 0 {
                payload.copy_within(..size, before);
                payload[..before].fill(0);
            }
        }
        Ok(Some(payload))
    }
}

/// Bounded, unpublished work for up to eight dirty leaves. The exclusive volume borrow
/// prevents edits, resize and re-prepare until the flush consumes or drops it.
#[must_use]
pub struct PreparedLocalVolumeFlush<'a> {
    volume: &'a mut PoolVolume,
    prepared: PreparedVolumeObjects,
    map_predecessor: Option<PinnedFlushPredecessor>,
}

/// Custody of the follower's export while a standalone pair is ready.
/// Packed bytes move with the export, so no edit can invalidate them.
pub struct ParkedLocalVolumeFlush {
    volume: PoolVolume,
    packed: Option<PreparedVolumeObjects>,
    returned: Option<Box<ReturnedFollowerPack>>,
}

struct ReturnedFollowerPack {
    prepared: PreparedVolumeObjects,
    map_predecessor: Option<PinnedFlushPredecessor>,
}

#[must_use]
pub struct PreparedPairFollower<'a> {
    flush: PreparedLocalVolumeFlush<'a>,
    returned: &'a mut Option<Box<ReturnedFollowerPack>>,
}

impl ParkedLocalVolumeFlush {
    pub fn volume(&self) -> &PoolVolume {
        &self.volume
    }

    pub fn into_volume(self) -> PoolVolume {
        self.volume
    }

    pub fn guarded_volume(&mut self) -> &mut PoolVolume {
        self.packed = None;
        self.returned = None;
        &mut self.volume
    }

    pub fn is_packed(&self) -> bool {
        self.packed.is_some()
    }

    pub fn prepare(&mut self, map: Option<ReadLocalFlushMap>) -> Option<PreparedPairFollower<'_>> {
        let flush = match (self.packed.take(), map) {
            (Some(prepared), map) => {
                let flush = PreparedLocalVolumeFlush { volume: &mut self.volume, prepared, map_predecessor: None };
                match map {
                    Some(map) => flush.with_read_map(map).ok()?,
                    None => flush,
                }
            }
            (None, Some(map)) => map.prepare(&mut self.volume).ok()?,
            (None, None) => self.volume.prepare_local_flush()?,
        };
        Some(PreparedPairFollower { flush, returned: &mut self.returned })
    }

    /// Reuse a private pack that never joined a pair. It has not observed
    /// a predecessor; serial selection must still verify the live map.
    pub fn restore_unjoined(self, slot: &mut Option<PoolVolume>) -> Option<PreparedLocalVolumeFlush<'_>> {
        let volume = slot.insert(self.volume);
        Some(PreparedLocalVolumeFlush { volume, prepared: self.packed?, map_predecessor: None })
    }

    /// Return the exclusive export to its queue before attempting serial I/O.
    pub fn restore(self, slot: &mut Option<PoolVolume>) -> Option<PreparedLocalVolumeFlush<'_>> {
        let volume = slot.insert(self.volume);
        let ReturnedFollowerPack { prepared, map_predecessor } = *self.returned?;
        Some(PreparedLocalVolumeFlush { volume, prepared, map_predecessor })
    }
}

/// A committed map root and its bounded touched descendants, pinned for reads only.
#[must_use]
pub struct PinnedLocalFlushMap {
    plan: LocalFlushMapPlan,
    walk: LocalFlushMapRead,
}

enum LocalFlushMapRead {
    Singleton(PreparedMemberNodeWalk),
    Mirror(PreparedMirrorMapPair),
}

/// The two roots keep separate bindings and path budgets on the shared pin.
#[must_use]
pub struct PinnedLocalFlushMapPair {
    plans: [Option<LocalFlushMapPlan>; 2],
    walks: LocalFlushMapPairRead,
}

enum LocalFlushMapPairRead {
    Singleton(PreparedMemberMapPair),
    Mirror(PreparedMirrorMapPair),
}

struct LocalFlushMapPlan {
    owner: Arc<PendingPayload>,
    root: DatasetRootRef,
    map: ImmutableObjectRef,
    level: u8,
    budget: usize,
    paths: [Option<u64>; PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS],
}

#[must_use]
pub struct ReadLocalFlushMap {
    predecessor: PinnedFlushPredecessor,
    node: VolumeMapNode,
    children: Vec<(ImmutableObjectRef, VolumeMapNode)>,
}

struct PinnedFlushPredecessor {
    owner: Arc<PendingPayload>,
    root: DatasetRootRef,
    key: ObjectKey,
    evidence: FlushMapEvidence,
}

enum FlushMapEvidence {
    Singleton {
        node: ObservedMemberNode,
        children: [Option<ObservedMemberNode>; PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS],
    },
    Mirror(Box<MirrorFlushMapEvidence>),
}

struct MirrorFlushMapEvidence {
    node: ObservedMirrorMapNode,
    children: [Option<ObservedMirrorMapNode>; PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS],
}

type FlushMapEdges = [Option<(u64, ObjectKey, [u8; 32])>; PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS];
type SelectFlushMapEdges<'a> = dyn FnMut(&[u8], u8, u64, (ObjectKey, [u8; 32])) -> Option<FlushMapEdges> + 'a;

impl PinnedFlushPredecessor {
    fn is_current(&self, volume: &PoolVolume, runtime: &PoolRuntime) -> bool {
        Arc::ptr_eq(&self.owner, &runtime.pending_payload)
            && self.root == volume.committed_reference
            && volume.root.map_root.is_some_and(|map| map.object_key == self.key)
            && match &self.evidence {
                FlushMapEvidence::Singleton { node, children } => node.is_current(runtime.pool())
                    && children.iter().flatten().all(|child| child.is_current(runtime.pool())),
                FlushMapEvidence::Mirror(map) => map.node.is_current(runtime.pool())
                    && map.children.iter().flatten().all(|child| child.is_current(runtime.pool())),
            }
    }
}

impl PinnedLocalFlushMap {
    pub fn read(self) -> Option<ReadLocalFlushMap> {
        let Self { plan, walk } = self;
        match walk {
            LocalFlushMapRead::Singleton(walk) => plan.read(walk.map_walk()),
            // Only the first position is populated by the serial caller.
            LocalFlushMapRead::Mirror(walks) => {
                let mut plan = Some(plan);
                let [read, _] = walks.read(|_, walk| plan.take()?.read_mirror(walk));
                read
            }
        }
    }
}

impl PinnedLocalFlushMapPair {
    pub fn read(self) -> [Option<ReadLocalFlushMap>; 2] {
        let Self { mut plans, walks } = self;
        match walks {
            LocalFlushMapPairRead::Singleton(walks) => walks.read(|side, walk| plans[side].take()?.read(walk)),
            LocalFlushMapPairRead::Mirror(walks) => walks.read(|side, walk| plans[side].take()?.read_mirror(walk)),
        }
    }
}

impl LocalFlushMapPlan {
    fn read(self, walk: MemberMapWalk<'_>) -> Option<ReadLocalFlushMap> {
        let (level, budget) = (self.level, self.budget);
        self.finish(|select| {
            let (node, children) = walk.read_map_descendants(level, budget, select)?;
            Some(FlushMapEvidence::Singleton { node, children })
        })
    }

    fn read_mirror(self, walk: MirrorMapWalk<'_>) -> Option<ReadLocalFlushMap> {
        let (level, budget) = (self.level, self.budget);
        self.finish(|select| {
            let (node, children) = walk.read_map_descendants(level, budget, select)?;
            Some(FlushMapEvidence::Mirror(Box::new(MirrorFlushMapEvidence { node, children })))
        })
    }

    fn finish(self, walk: impl FnOnce(&mut SelectFlushMapEdges<'_>) -> Option<FlushMapEvidence>) -> Option<ReadLocalFlushMap> {
        let mut node = None;
        let mut children = Vec::new();
        let evidence = walk(&mut |bytes, level, prefix, (object_key, digest)| {
            let map = decode_volume_map_at_level(bytes, level).ok()?;
            let mut edges = [None; PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS];
            if level != 0 {
                let parent_shift = 8 * (level + 1);
                let child_shift = 8 * level;
                let mut last = None;
                let mut slots = edges.iter_mut();
                for index in self.paths.into_iter().flatten().filter(|index| index >> parent_shift == prefix) {
                    let child = index >> child_shift;
                    if last == Some(child) { continue; }
                    last = Some(child);
                    if let Some(reference) = map.children.get(&(child as u8)) {
                        *slots.next()? = Some((child, reference.object_key, reference.digest));
                    }
                }
            }
            if level == self.level {
                node = Some(map);
            } else {
                children.push((ImmutableObjectRef { object_key, digest }, map));
            }
            Some(edges)
        })?;
        Some(ReadLocalFlushMap {
            predecessor: self.predecessor(evidence),
            node: node?, children,
        })
    }

    fn predecessor(self, evidence: FlushMapEvidence) -> PinnedFlushPredecessor {
        PinnedFlushPredecessor { owner: self.owner, root: self.root, key: self.map.object_key, evidence }
    }
}

impl ReadLocalFlushMap {
    /// Pack privately; the flush must recheck the import, predecessor and
    /// raw birth under the owner before it can publish this result.
    pub fn prepare(self, volume: &mut PoolVolume) -> Result<PreparedLocalVolumeFlush<'_>> {
        CapturedLocalMapFlush { volume, node: self.node, children: self.children,
            map_predecessor: Some(self.predecessor), packed: None }.prepare()
    }
}

/// A verified predecessor and its touched paths. The exclusive handle
/// borrow keeps the captured nodes tied to the same dirty leaves.
#[must_use]
pub struct CapturedLocalMapFlush<'a> {
    volume: &'a mut PoolVolume,
    node: VolumeMapNode,
    children: Vec<(ImmutableObjectRef, VolumeMapNode)>,
    map_predecessor: Option<PinnedFlushPredecessor>,
    packed: Option<PreparedVolumeObjects>,
}

impl<'a> CapturedLocalMapFlush<'a> {
    pub fn prepare(self) -> Result<PreparedLocalVolumeFlush<'a>> {
        let Self { volume, node, children, map_predecessor, packed } = self;
        let generation = next_generation(volume.root.generation)?;
        let mut prepared = packed.unwrap_or_else(|| {
            let mut objects = Vec::new();
            let edits = volume.pack_dirty_leaves(generation, volume_ranges::PAYLOAD_BLOCKS, &mut objects);
            PreparedVolumeObjects { successor: PreparedVolumeSuccessor::Leaves(edits), objects }
        });
        prepared.encode_captured_map(volume, generation, node, children)?;
        Ok(PreparedLocalVolumeFlush { volume, prepared, map_predecessor })
    }
}

enum PreparedVolumeSuccessor {
    Leaves(Vec<(u64, Option<ImmutableObjectRef>)>),
    Ready(EncodedVolumeRoot),
}

struct EncodedVolumeRoot {
    root: VolumeRoot,
    reference: DatasetRootRef,
    bytes: Vec<u8>,
}

struct PreparedVolumeObjects {
    successor: PreparedVolumeSuccessor,
    objects: Vec<(ObjectKey, Vec<u8>)>,
}

impl PreparedVolumeObjects {
    fn encode_captured_map(
        &mut self,
        volume: &PoolVolume,
        generation: u64,
        node: VolumeMapNode,
        children: Vec<(ImmutableObjectRef, VolumeMapNode)>,
    ) -> Result<()> {
        let PreparedVolumeSuccessor::Leaves(edits) = &self.successor else {
            unreachable!("captured map follows a leaf pack");
        };
        let root = rewrite_volume_map_node(
            &mut VolumeMapSource::Captured(children), volume.dataset_id, node, edits, &mut self.objects,
        )?;
        self.successor = PreparedVolumeSuccessor::Ready(volume.encode_successor(generation, root));
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct LocalVolumePublication {
    inventory_retirement_active: bool,
    standalone: bool,
}

impl LocalVolumePublication {
    const ORDINARY: Self = Self::mounted(false);
    const STANDALONE: Self = Self {
        inventory_retirement_active: true,
        standalone: true,
    };

    const fn mounted(inventory_retirement_active: bool) -> Self {
        Self {
            inventory_retirement_active,
            standalone: false,
        }
    }
}

/// Result of a prepared pair attempt. A clean refusal can return the
/// leader's verified pack, still exclusively borrowed from its export.
pub enum PreparedStandalonePair<'a> {
    Published,
    Declined(Option<PreparedLocalVolumeFlush<'a>>),
}

impl<'a> PreparedLocalVolumeFlush<'a> {
    /// The exclusive export still owns the map bindings of a packed pair side.
    pub fn volume(&self) -> &PoolVolume {
        self.volume
    }

    /// The serial caller already owns the bounded leaf pack. Pin only when
    /// the map is still needed; the live owner must recheck it at selection.
    pub fn pin_map(&self, runtime: &PoolRuntime) -> Result<Option<PinnedLocalFlushMap>> {
        if matches!(self.prepared.successor, PreparedVolumeSuccessor::Leaves(_)) {
            self.volume.pin_coupled_local_flush_map(runtime)
        } else {
            Ok(None)
        }
    }

    /// Authenticate the guarded fallback against this pack's exclusive export.
    pub fn capture_map(self, runtime: &PoolRuntime) -> Result<CapturedLocalMapFlush<'a>> {
        if !matches!(self.prepared.successor, PreparedVolumeSuccessor::Leaves(_)) {
            return Err(PoolRuntimeError::InvalidVolume("flush map has already been prepared"));
        }
        let mut captured = self.volume.capture_local_flush_map(runtime)?;
        captured.packed = Some(self.prepared);
        Ok(captured)
    }

    /// Finish the successor using the existing leaves, without packing again.
    pub fn with_read_map(mut self, read: ReadLocalFlushMap) -> Result<Self> {
        let generation = next_generation(self.volume.root.generation)?;
        self.prepared.encode_captured_map(self.volume, generation, read.node, read.children)?;
        self.map_predecessor = Some(read.predecessor);
        Ok(self)
    }

    /// A clean refusal can reuse the leader's ready successor, not a
    /// successor assembled from a stale or guarded map during the attempt.
    pub fn try_flush_standalone_pair(
        self,
        follower: PreparedPairFollower<'_>,
        runtime: &mut PoolRuntime,
    ) -> Result<PreparedStandalonePair<'a>> {
        let PreparedPairFollower { flush: other, returned } = follower;
        let left_current = self.is_current_for_pair(runtime);
        let right_current = other.is_current_for_pair(runtime);
        let reusable = left_current && matches!(self.prepared.successor, PreparedVolumeSuccessor::Ready(_));
        let return_follower = right_current && matches!(other.prepared.successor, PreparedVolumeSuccessor::Ready(_));
        let Self { volume, prepared, map_predecessor } = self;
        let mut left = left_current.then_some(prepared);
        let mut right = right_current.then_some(other.prepared);
        if volume.try_flush_standalone_pair_with(other.volume, runtime, &mut left, &mut right)? {
            return Ok(PreparedStandalonePair::Published);
        }
        if return_follower {
            *returned = right.map(|prepared| Box::new(ReturnedFollowerPack {
                prepared, map_predecessor: other.map_predecessor,
            }));
        }
        Ok(PreparedStandalonePair::Declined(if reusable {
            left.map(|prepared| Self { volume, prepared, map_predecessor })
        } else {
            None
        }))
    }

    fn is_current_for_pair(&self, runtime: &PoolRuntime) -> bool {
        match &self.map_predecessor {
            Some(prior) => prior.is_current(self.volume, runtime),
            None => matches!(self.prepared.successor, PreparedVolumeSuccessor::Leaves(_))
                || self.volume.root.map_root.is_none(),
        }
    }

    pub fn flush(self, runtime: &mut PoolRuntime) -> Result<()> {
        self.flush_with_withdrawal(runtime, false, &mut || {})
    }

    /// Standalone export keeps the same inventory retirement as a guarded flush.
    pub fn flush_standalone(self, runtime: &mut PoolRuntime) -> Result<()> {
        self.flush_prepared(runtime, LocalVolumePublication::STANDALONE, &mut || {})
    }

    /// The caller can keep unrelated reads admitted until this flush would
    /// leave the verified append-only path. Errors must stop new admission.
    /// A caller with an active named retirement path can leave exact old
    /// mirror births with the inventories instead of writing reclaim rows.
    pub fn flush_with_withdrawal(
        self,
        runtime: &mut PoolRuntime,
        inventory_retirement_active: bool,
        withdraw: &mut dyn FnMut(),
    ) -> Result<()> {
        self.flush_prepared(
            runtime,
            LocalVolumePublication::mounted(inventory_retirement_active),
            withdraw,
        )
    }

    fn flush_prepared(
        self,
        runtime: &mut PoolRuntime,
        publication: LocalVolumePublication,
        withdraw: &mut dyn FnMut(),
    ) -> Result<()> {
        // Packing also ran outside the owner. If the read birth has since
        // changed, use ordinary guarded preparation, not the speculative map.
        let prepared = self.map_predecessor.as_ref().is_none_or(|prior| prior.is_current(self.volume, runtime))
            .then_some(self.prepared);
        let result = self
            .volume
            .flush_inner(runtime, None, prepared, publication, withdraw);
        if result.is_err() {
            withdraw();
        }
        result
    }
}

impl PoolVolume {
    /// Effective named-volume property pinned when the local export opened.
    #[must_use]
    pub fn export_read_only(&self) -> bool {
        self.export_pin.as_ref().is_some_and(|pin| pin.read_only)
    }

    #[must_use]
    pub fn dataset_id(&self) -> DatasetId {
        self.dataset_id
    }

    #[must_use]
    pub fn geometry(&self) -> VolumeGeometry {
        self.root.geometry
    }

    pub fn read_blocks(
        &self,
        runtime: &PoolRuntime,
        start_block: u64,
        block_count: u64,
    ) -> Result<Vec<u8>> {
        self.claim.check_owner(runtime, self.dataset_id)?;
        let (byte_offset, byte_len) = self.read_bounds(start_block, block_count)?;
        let mut output = vec![0_u8; byte_len];
        let mut copied = 0usize;
        while copied < byte_len {
            let absolute = byte_offset
                .checked_add(copied)
                .ok_or(PoolRuntimeError::Bounds)?;
            let chunk_index = u64::try_from(absolute / VOLUME_CHUNK_SIZE)
                .map_err(|_| PoolRuntimeError::Bounds)?;
            let within = absolute % VOLUME_CHUNK_SIZE;
            let take = (VOLUME_CHUNK_SIZE - within).min(byte_len - copied);
            self.read_chunk_range(
                runtime,
                chunk_index,
                within,
                &mut output[copied..copied + take],
            )?;
            copied += take;
        }
        Ok(output)
    }

    /// Admit one small, clean range within the local map budget under the local Pool owner.
    /// Unsupported geometry or an unavailable shared pin stays guarded.
    pub fn prepare_volume_map_read(
        &self,
        runtime: &PoolRuntime,
        start_block: u64,
        block_count: u64,
        standalone: bool,
    ) -> Result<Option<PreparedVolumeMapRead<'_>>> {
        use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
        self.claim.check_owner(runtime, self.dataset_id)?;
        let (offset, len) = self.read_bounds(start_block, block_count)?;
        let within = offset % VOLUME_CHUNK_SIZE;
        let limit = if standalone { VOLUME_CHUNK_SIZE } else { PAYLOAD_BLOCKS * BLOCK };
        if len == 0 || len > limit {
            return Ok(None);
        }
        let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
        let second_chunk = (within + len > VOLUME_CHUNK_SIZE).then_some(chunk + 1);
        let pool = runtime.pool();
        let level = self.root.geometry.map_level();
        if self.export_pin.is_none() || level > PreparedMemberNodeWalk::MAX_PATH_LEVEL
            || self.dirty_ranges.contains_key(&chunk)
            || second_chunk.is_some_and(|second| self.dirty_ranges.contains_key(&second))
            || pool.mutation_requires_reopen()
        {
            return Ok(None);
        }
        let Some(map) = self.root.map_root else { return Ok(None); };
        let read = if len <= PAYLOAD_BLOCKS * BLOCK
            && !runtime.publication_requires_reopen() && pool.has_complete_raw_protection_mirror()
            && runtime.dataset_root(self.dataset_id) == Some(self.committed_reference)
        {
            pool.prepare_mirror_map_pair([Some((map.object_key, map.digest)), None])?.map(PinnedVolumeLeafPaths::Mirror)
        } else {
            pool.prepare_published_member_node_walk(map.object_key, map.digest)?
                .map(PinnedVolumeLeafPaths::Singleton)
        };
        let Some(read) = read else { return Ok(None); };
        Ok(Some(PreparedVolumeMapRead { volume: self, chunk, second_chunk, level, within, len, read }))
    }

    /// Select one standalone export block under the owner. If a member pin
    /// cannot carry the read outside the owner, use the same checked spans.
    pub fn prepare_local_export_block_read(
        &self,
        runtime: &PoolRuntime,
        block: u64,
    ) -> Result<LocalExportBlockRead<'_>> {
        self.select_local_export_block_read(runtime, block, true)
    }

    /// Retry after a deferred check refused. The original owner-side receipt
    /// observation must still report corruption before ordinary fallback.
    pub fn retry_local_export_block_read(&self, runtime: &PoolRuntime, block: u64) -> Result<Vec<u8>> {
        match self.select_local_export_block_read(runtime, block, false)? {
            LocalExportBlockRead::Complete(bytes) => Ok(bytes),
            LocalExportBlockRead::Detached(plan) => match plan.read()? {
                Some(bytes) => Ok(bytes),
                None => self.read_blocks(runtime, block, 1),
            },
        }
    }

    fn select_local_export_block_read(
        &self,
        runtime: &PoolRuntime,
        block: u64,
        defer_receipt: bool,
    ) -> Result<LocalExportBlockRead<'_>> {
        use volume_ranges::BLOCK;
        self.claim.check_owner(runtime, self.dataset_id)?;
        let (offset, len) = self.read_bounds(block, 1)?;
        let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
        if self.export_pin.is_none() || len != BLOCK || self.dirty_ranges.contains_key(&chunk) {
            return self
                .read_blocks(runtime, block, 1)
                .map(LocalExportBlockRead::Complete);
        }
        let pool = runtime.pool();
        let within = offset % VOLUME_CHUNK_SIZE;
        let Some(leaf) = lookup_volume_map(
            pool,
            self.root.map_root,
            self.root.geometry.map_level(),
            chunk,
        )?
        else {
            return Ok(LocalExportBlockRead::Complete(vec![0; BLOCK]));
        };
        let spans = volume_leaf_spans(pool, leaf)?;
        self.select_clean_export_spans(pool, &spans, within, BLOCK, defer_receipt, false)
    }

    fn select_clean_export_spans(
        &self,
        pool: &Pool,
        spans: &[volume_ranges::Span],
        within: usize,
        len: usize,
        defer_receipt: bool,
        defer_pair_receipt: bool,
    ) -> Result<LocalExportBlockRead<'_>> {
        let mut deferred_range_receipt = false;
        if let Some(read) = Self::prepare_read_spans(spans, within, len, true, |keys| {
            if defer_receipt && (keys.len() == 1 || defer_pair_receipt) {
                if let Some(plan) = pool.prepare_published_member_reads_by_digest(keys)? {
                    deferred_range_receipt = keys.len() == 2;
                    return Ok(Some(plan));
                }
            }
            pool.prepare_member_reads_by_digest(keys)
        })? {
            return Ok(LocalExportBlockRead::Detached(PreparedLocalVolumeRead {
                _volume: self,
                deferred_range_receipt,
                overlay: None,
                read,
            }));
        }
        if defer_pair_receipt {
            let end = within + len;
            if let [left, right] = overlapping_volume_spans(spans, within, end) {
                // Shared bindings already tried the bounded plan. Only try a
                // distinct pair here, after the short contiguous plan declines.
                if left.reference.object_key != right.reference.object_key {
                    if let Some(read) = self.prepare_padded_pair(pool, within..end, [left, right], [0; 2])? {
                        return Ok(LocalExportBlockRead::Detached(read));
                    }
                }
            }
        }
        let mut bytes = vec![0; len];
        read_volume_spans(pool, spans, within, &mut bytes)?;
        Ok(LocalExportBlockRead::Complete(bytes))
    }

    /// Use the same coverage decision for hosted and local reads. An
    /// absent map proves zeroes, not the absence of accepted writes.
    fn private_export(&self, offset: usize, len: usize, limit: usize) -> Option<volume_ranges::ExportEdits<'_>> {
        if self.export_pin.is_none() || len == 0 || len > VOLUME_CHUNK_SIZE { return None; }
        let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
        let within = offset % VOLUME_CHUNK_SIZE;
        let edits = self.export_edits(chunk, within, len);
        if self.root.map_root.is_some() {
            if len > limit || !self.dirty_ranges.contains_key(&chunk)
                || (within + len > VOLUME_CHUNK_SIZE && !self.dirty_ranges.contains_key(&(chunk + 1)))
            { return None; }
        }
        if volume_ranges::clean_read_spans(edits.leaves, within, len).next().is_some() { return None; }
        Some(edits)
    }

    fn export_edits(&self, chunk: u64, within: usize, len: usize) -> volume_ranges::ExportEdits<'_> {
        volume_ranges::ExportEdits { within, len, leaves: std::array::from_fn(|i| {
            volume_ranges::LeafView::new(&[], self.dirty_ranges.get(&(chunk + i as u64)))
        }) }
    }

    pub fn read_private_export_blocks(&self, start_block: u64, block_count: u64, standalone: bool)
        -> Result<Option<Vec<u8>>>
    {
        let (offset, len) = self.read_bounds(start_block, block_count)?;
        let limit = if standalone { VOLUME_CHUNK_SIZE } else { 128 * 1024 };
        Ok(self.private_export(offset, len, limit).map(volume_ranges::ExportEdits::assemble))
    }

    /// Prepare a bounded export read. Dirty leaves use the same uncovered
    /// ranges as hosted and guarded execution, including explicit discards.
    pub fn prepare_local_export_read(
        &self,
        runtime: &PoolRuntime,
        start_block: u64,
        block_count: u64,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        self.prepare_export_range(runtime, start_block, block_count, false)
    }

    /// Also allow a standalone range within one allocation to defer its
    /// receipt read. The caller must retry under the owner on refusal.
    pub fn prepare_standalone_export_range(
        &self,
        runtime: &PoolRuntime,
        start_block: u64,
        block_count: u64,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        self.prepare_export_range(runtime, start_block, block_count, true)
    }

    fn prepare_export_range(
        &self,
        runtime: &PoolRuntime,
        start_block: u64,
        block_count: u64,
        defer_receipt: bool,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        self.claim.check_owner(runtime, self.dataset_id)?;
        let (offset, len) = self.read_bounds(start_block, block_count)?;
        if self.export_pin.is_none() { return Ok(None); }
        self.prepare_read_plan(runtime, offset, len, defer_receipt)
    }

    /// Keep a detached, clean one-block read and its exact root pin together.
    /// If it cannot detach, finish from the same authenticated span selection
    /// before releasing the owner. Never retain the spans across requests.
    pub fn prepare_committed_block_read(
        self,
        runtime: &PoolRuntime,
        block: u64,
    ) -> Result<CommittedVolumeBlockRead> {
        self.claim.check_owner(runtime, self.dataset_id)?;
        let (offset, len) = self.read_bounds(block, 1)?;
        if self.export_pin.is_some() || !self.dirty_ranges.is_empty() || len != volume_ranges::BLOCK {
            return Ok(CommittedVolumeBlockRead::Locked(self));
        }
        let pool = runtime.pool();
        let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
        let within = offset % VOLUME_CHUNK_SIZE;
        let leaf = lookup_volume_map(pool, self.root.map_root, self.root.geometry.map_level(), chunk)?;
        let Some(leaf) = leaf else {
            return Ok(CommittedVolumeBlockRead::Complete(vec![0; len]));
        };
        let selected = volume_ranges::select(
            &load_immutable_ref(pool, leaf)?,
            (within / volume_ranges::BLOCK) as u16,
        )?;
        let spans = selected.as_slice();
        if let Some(read) = Self::prepare_read_spans(spans, within, len, false, |keys| pool.prepare_member_reads_by_digest(keys))? {
            return Ok(CommittedVolumeBlockRead::Detached(PreparedCommittedVolumeRead {
                _volume: self,
                read,
            }));
        }
        let mut bytes = vec![0; len];
        read_volume_spans(pool, spans, within, &mut bytes)?;
        Ok(CommittedVolumeBlockRead::Complete(bytes))
    }

    fn prepare_read_plan(
        &self,
        runtime: &PoolRuntime,
        offset: usize,
        len: usize,
        defer_receipt: bool,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
        let within = offset % VOLUME_CHUNK_SIZE;
        if len == 0 || len > PAYLOAD_BLOCKS * BLOCK {
            return Ok(None);
        }
        let pool = runtime.pool();
        let chunk = (offset / VOLUME_CHUNK_SIZE) as u64;
        let first_len = len.min(VOLUME_CHUNK_SIZE - within);
        let dirty = self.dirty_ranges.get(&chunk);
        let next_dirty = if first_len != len { self.dirty_ranges.get(&(chunk + 1)) } else { None };
        let mut left_edits = volume_ranges::read_edits(dirty, within, first_len);
        let mut right_edits = volume_ranges::read_edits(next_dirty, 0, len - first_len);
        let first_left = left_edits.next();
        let first_right = right_edits.next();
        if first_left.is_some() || first_right.is_some() {
            let (left_base, right_base) = if first_len == len {
                // The old single-leaf plan needs one allocation and at
                // most three edits. Only one leading edit can extend its
                // start beyond the base. Reject an implicit trailing hole.
                let more = left_edits.take(3).count();
                if more == 3 || len == (more + 1) * BLOCK { return Ok(None); }
                let start = within + if more == 0 && first_left == Some((within / BLOCK) as u16) { BLOCK } else { 0 };
                let base = &dirty.expect("requested edit has a private leaf").base;
                if !matches!(overlapping_volume_spans(base, start, within + len), [span]
                    if usize::from(span.start) * BLOCK <= start && usize::from(span.end()) * BLOCK >= within + len)
                { return Ok(None); }
                (std::borrow::Cow::Borrowed(base.as_slice()), None)
            } else {
                // Match the existing two-leaf envelope before masking any
                // edits. A narrow pinned pair still needs a clean slice
                // on each side, and permits at most one edit per leaf.
                if left_edits.next().is_some() || right_edits.next().is_some() { return Ok(None); }
                let Some(left) = self.export_read_spans(pool, chunk)? else { return Ok(None); };
                let Some(right) = self.export_read_spans(pool, chunk + 1)? else { return Ok(None); };
                if Self::two_leaf_sources(within, len - first_len, [&left, &right]).is_none() {
                    return Ok(None);
                }
                (left, Some(right))
            };
            let views = [volume_ranges::LeafView::new(&left_base, dirty),
                volume_ranges::LeafView::new(right_base.as_deref().unwrap_or(&[]), next_dirty)];
            if first_len != len && (views[0].clean(within, first_len).next().is_none()
                || views[1].clean(0, len - first_len).next().is_none())
            { return Ok(None); }
            let spans = volume_ranges::clean_read_spans(views, within, len);
            let Some((bindings, output)) = Self::scatter_volume_spans(within..within + len, spans, VolumeScatter::Immutable) else {
                return Ok(None);
            };
            let Some((plan, deferred_range_receipt)) = Self::prepare_exact_read_bindings(pool, &bindings, defer_receipt)?
            else { return Ok(None); };
            return Ok(Some(PreparedLocalVolumeRead {
                _volume: self, deferred_range_receipt, overlay: Some((chunk, within)),
                read: VolumeReadPlan { plan: plan.into(), output },
            }));
        }
        let left_base = self.export_read_spans(pool, chunk)?;
        let Some(spans) = left_base else { return Ok(None); };
        if first_len == len {
            let mut deferred_range_receipt = false;
            let read = Self::prepare_read_spans(&spans, within, len, true, |keys| {
                if defer_receipt && dirty.is_none() {
                    if let Some(plan) = pool.prepare_published_member_reads_by_digest(keys)? {
                        deferred_range_receipt = true;
                        return Ok(Some(plan));
                    }
                }
                pool.prepare_member_reads_by_digest(keys)
            })?;
            return Ok(read.map(|read| PreparedLocalVolumeRead {
                _volume: self, deferred_range_receipt, overlay: None, read,
            }));
        }

        let Some(next) = self.export_read_spans(pool, chunk + 1)? else { return Ok(None); };
        self.prepare_two_leaf_payload(pool, within, len - first_len, [&spans, &next], defer_receipt)
    }

    fn two_leaf_sources<'s>(within: usize, right_len: usize,
        [spans, right_spans]: [&'s [volume_ranges::Span]; 2],
    ) -> Option<[&'s volume_ranges::Span; 2]> {
        use volume_ranges::BLOCK;
        let left = spans.last()?;
        let left_end = usize::from(left.end()) * BLOCK;
        if left_end <= within || usize::from(left.start) * BLOCK > within { return None; }
        let right = right_spans.first()?;
        let right_start = usize::from(right.start) * BLOCK;
        let gap = VOLUME_CHUNK_SIZE - left_end + right_start;
        if gap > 2 * BLOCK || right_start >= right_len || usize::from(right.end()) * BLOCK < right_len
            || left.reference.object_key == right.reference.object_key
        { return None; }
        Some([left, right])
    }

    fn prepare_exact_read_bindings(pool: &Pool, keys: &[(ObjectKey, [u8; 32], u64)], defer_receipt: bool)
        -> Result<Option<(PreparedMemberReads, bool)>>
    {
        if defer_receipt {
            if let Some(plan) = pool.prepare_published_member_reads_by_digest(keys)? {
                return Ok(Some((plan, true)));
            }
        }
        Ok(pool.prepare_member_reads_by_digest(keys)?.map(|plan| (plan, false)))
    }

    fn prepare_two_leaf_payload<'a>(
        &'a self,
        pool: &Pool,
        within: usize,
        right_len: usize,
        spans: [&[volume_ranges::Span]; 2],
        defer_receipt: bool,
    ) -> Result<Option<PreparedLocalVolumeRead<'a>>> {
        use volume_ranges::BLOCK;
        let Some([left, right]) = Self::two_leaf_sources(within, right_len, spans) else { return Ok(None); };
        let left_end = usize::from(left.end()) * BLOCK;
        let right_start = usize::from(right.start) * BLOCK;
        let gap = VOLUME_CHUNK_SIZE - left_end + right_start;
        let (Some(left_key), Some(right_key)) =
            (volume_span_read_binding(left), volume_span_read_binding(right))
        else {
            return Ok(None);
        };
        let Some((plan, deferred_range_receipt)) = Self::prepare_exact_read_bindings(pool, &[left_key, right_key], defer_receipt)?
        else { return Ok(None); };
        let first = usize::from(left.offset) * BLOCK + within - usize::from(left.start) * BLOCK;
        let second = usize::from(right.offset) * BLOCK;
        Ok(Some(PreparedLocalVolumeRead {
            _volume: self,
            deferred_range_receipt,
            overlay: None,
            read: VolumeReadPlan {
                plan: plan.into(),
                output: VolumeReadOutput::Range {
                    first: first..first + left_end - within,
                    second: Some((gap, second..second + right_len - right_start)),
                    padding: None,
                },
            },
        }))
    }

    fn prepare_mapped_padding(
        &self,
        pool: &Pool,
        spans: &[volume_ranges::Span],
        within: usize,
        len: usize,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
        let end = within + len;
        let spans = overlapping_volume_spans(spans, within, end);
        match spans {
            [span] => self.prepare_padded_span(pool, within..end, span, 0),
            [left, right] if len > PAYLOAD_BLOCKS * BLOCK
                || left.reference.object_key == right.reference.object_key => {
                self.prepare_padded_pair(pool, within..end, [left, right], [0; 2])
            }
            [_, _, _, ..] => self.prepare_scattered_spans(
                pool, within..end, spans.iter().map(|span| (span, 0)),
            ),
            _ => Ok(None),
        }
    }

    fn prepare_padded_span(
        &self,
        pool: &Pool,
        range: std::ops::Range<usize>,
        span: &volume_ranges::Span,
        leaf_origin: usize,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        use volume_ranges::BLOCK;
        let start = range.start.max(leaf_origin + usize::from(span.start) * BLOCK);
        let end = range.end.min(leaf_origin + usize::from(span.end()) * BLOCK);
        if start == range.start && end == range.end { return Ok(None); }
        self.prepare_single_padded_payload(
            pool, std::slice::from_ref(span), start - leaf_origin, end - start,
            ReadPadding { before: start - range.start, after: range.end - end },
        )
    }

    fn prepare_padded_pair(
        &self,
        pool: &Pool,
        range: std::ops::Range<usize>,
        [left, right]: [&volume_ranges::Span; 2],
        [left_leaf, right_leaf]: [usize; 2],
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        use volume_ranges::BLOCK;
        let (Some(a), Some(b)) = (volume_span_read_binding(left), volume_span_read_binding(right))
        else { return Ok(None); };
        if a.0 == b.0 {
            return self.prepare_scattered_spans(pool, range, [(left, left_leaf), (right, right_leaf)].into_iter());
        }
        let Some(plan) = pool.prepare_published_member_reads_by_digest(&[a, b])?
        else { return Ok(None); };
        // Both ordered, disjoint spans overlap the request. Translate from
        // their leaf coordinates before placing the holes.
        let left_origin = left_leaf + usize::from(left.start) * BLOCK;
        let left_start = range.start.max(left_origin);
        let left_end = left_leaf + usize::from(left.end()) * BLOCK;
        let right_start = right_leaf + usize::from(right.start) * BLOCK;
        let right_end = range.end.min(right_leaf + usize::from(right.end()) * BLOCK);
        let first = usize::from(left.offset) * BLOCK + left_start - left_origin;
        let second = usize::from(right.offset) * BLOCK;
        let second = second..second + right_end - right_start;
        Ok(Some(PreparedLocalVolumeRead {
            _volume: self,
            deferred_range_receipt: true,
            overlay: None,
            read: VolumeReadPlan {
                plan: plan.into(),
                output: VolumeReadOutput::Range {
                    first: first..first + left_end - left_start,
                    second: Some((right_start - left_end, second)),
                    padding: Some(ReadPadding { before: left_start - range.start, after: range.end - right_end }),
                },
            },
        }))
    }

    fn prepare_scattered_spans<'s>(
        &self,
        pool: &Pool,
        range: std::ops::Range<usize>,
        spans: impl Iterator<Item = (&'s volume_ranges::Span, usize)>,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        let Some((bindings, output)) = Self::scatter_volume_spans(
            range, spans.map(|(span, leaf)| (*span, leaf)), VolumeScatter::Immutable,
        ) else { return Ok(None); };
        let Some(plan) = pool.prepare_published_member_reads_by_digest(&bindings)?
        else { return Ok(None); };
        Ok(Some(PreparedLocalVolumeRead {
            _volume: self,
            deferred_range_receipt: true,
            overlay: None,
            read: VolumeReadPlan { plan: plan.into(), output },
        }))
    }

    fn scatter_volume_spans(
        range: std::ops::Range<usize>,
        spans: impl Iterator<Item = (volume_ranges::Span, usize)>,
        scope: VolumeScatter,
    ) -> Option<(Vec<(ObjectKey, [u8; 32], u64)>, VolumeReadOutput)> {
        use volume_ranges::BLOCK;
        // Bound by the logical range, not by an individual physical
        // allocation. Even a fragment belongs to a distinct block.
        if range.is_empty() { return None; }
        let blocks = range.end.div_ceil(BLOCK).checked_sub(range.start / BLOCK)?;
        if blocks > VOLUME_CHUNK_SIZE / BLOCK { return None; }
        let limit = match scope {
            VolumeScatter::Immutable => blocks.min(volume_ranges::PAYLOAD_BLOCKS),
            #[cfg(target_os = "linux")]
            VolumeScatter::Hosted => blocks,
        };
        let mut bindings: Vec<(ObjectKey, [u8; 32], u64)> = Vec::with_capacity(limit);
        let mut slices = Vec::with_capacity(limit);
        let mut previous_end = range.start;
        for (span, leaf) in spans {
            if slices.len() == limit { return None; }
            let binding = volume_span_read_binding(&span)?;
            let index = match bindings.iter().position(|row| row.0 == binding.0) {
                Some(index) if bindings[index] == binding => index,
                Some(_) => return None,
                None => {
                    let index = bindings.len();
                    bindings.push(binding);
                    index
                }
            };
            let origin = leaf + usize::from(span.start) * BLOCK;
            let start = range.start.max(origin);
            let end = range.end.min(leaf + usize::from(span.end()) * BLOCK);
            if start < previous_end || start >= end { return None; }
            previous_end = end;
            let source = usize::from(span.offset) * BLOCK + start - origin;
            let source_end = source + end - start;
            if source_end as u64 > binding.2 { return None; }
            slices.push(VolumeReadSlice {
                offset: start - range.start,
                source: source..source_end,
                allocation: index,
            });
        }
        if slices.is_empty() { return None; }
        Some((bindings, VolumeReadOutput::Scatter { len: range.len(), slices }))
    }

    fn prepare_single_padded_payload(
        &self,
        pool: &Pool,
        spans: &[volume_ranges::Span],
        within: usize,
        len: usize,
        padding: ReadPadding,
    ) -> Result<Option<PreparedLocalVolumeRead<'_>>> {
        let Some(mut read) = Self::prepare_read_spans(spans, within, len, false, |keys| {
            pool.prepare_published_member_reads_by_digest(keys)
        })? else { return Ok(None); };
        let VolumeReadOutput::Range { padding: target, .. } = &mut read.output else {
            unreachable!("single span prepares a contiguous range");
        };
        *target = Some(padding);
        Ok(Some(PreparedLocalVolumeRead {
            _volume: self, deferred_range_receipt: true, overlay: None, read,
        }))
    }

    fn export_read_spans(
        &self,
        pool: &Pool,
        chunk: u64,
    ) -> Result<Option<std::borrow::Cow<'_, [volume_ranges::Span]>>> {
        use std::borrow::Cow;
        if let Some(dirty) = self.dirty_ranges.get(&chunk) {
            // The guarded reader already uses this authenticated base. The
            // export borrow keeps its overlay fixed while the payload is read.
            return Ok(Some(Cow::Borrowed(&dirty.base)));
        }
        let Some(leaf) = lookup_volume_map(pool, self.root.map_root, self.root.geometry.map_level(), chunk)? else {
            return Ok(None);
        };
        Ok(Some(Cow::Owned(volume_leaf_spans(pool, leaf)?)))
    }

    fn prepare_read_spans<P: Into<VolumeAllocationRead>>(
        spans: &[volume_ranges::Span],
        within: usize,
        len: usize,
        allow_pair: bool,
        prepare: impl FnOnce(&[(ObjectKey, [u8; 32], u64)]) -> tidefs_local_object_store::Result<Option<P>>,
    ) -> Result<Option<VolumeReadPlan>> {
        use volume_ranges::BLOCK;
        let end = within + len;
        let index = spans.partition_point(|span| usize::from(span.end()) * BLOCK <= within);
        let Some(span) = spans.get(index) else {
            return Ok(None);
        };
        let span_start = usize::from(span.start) * BLOCK;
        let span_end = usize::from(span.end()) * BLOCK;
        let Some(first_key) = volume_span_read_binding(span) else {
            return Ok(None);
        };
        if span_start > within {
            return Ok(None);
        }
        let offset = usize::from(span.offset) * BLOCK + within - span_start;
        let first = offset..offset + end.min(span_end) - within;
        let mut keys = [first_key; 2];
        let second = if end > span_end {
            if !allow_pair {
                return Ok(None);
            }
            let Some(span) = spans.get(index + 1) else {
                return Ok(None);
            };
            let next_start = usize::from(span.start) * BLOCK;
            let Some(gap) = next_start.checked_sub(span_end) else {
                return Ok(None);
            };
            if gap > BLOCK || end <= next_start
                || end > usize::from(span.end()) * BLOCK
                || span.reference.object_key == first_key.0
            {
                return Ok(None);
            }
            let Some(key) = volume_span_read_binding(span) else {
                return Ok(None);
            };
            keys[1] = key;
            let offset = usize::from(span.offset) * BLOCK;
            Some((gap, offset..offset + end - next_start))
        } else {
            None
        };
        let count = 1 + usize::from(second.is_some());
        let Some(plan) = prepare(&keys[..count])? else {
            return Ok(None);
        };
        Ok(Some(VolumeReadPlan { plan: plan.into(), output: VolumeReadOutput::Range { first, second, padding: None } }))
    }

    fn read_bounds(&self, start_block: u64, block_count: u64) -> Result<(usize, usize)> {
        self.check_range(start_block, block_count)?;
        let block_size = usize::try_from(self.root.geometry.block_size_bytes)
            .map_err(|_| PoolRuntimeError::Bounds)?;
        let bytes = |blocks| {
            usize::try_from(blocks).ok().and_then(|blocks| blocks.checked_mul(block_size))
                .ok_or(PoolRuntimeError::Bounds)
        };
        Ok((bytes(start_block)?, bytes(block_count)?))
    }

    pub fn write_blocks(
        &mut self,
        runtime: &PoolRuntime,
        start_block: u64,
        payload: &[u8],
    ) -> Result<()> {
        self.write_blocks_with_zero_mapping_policy(runtime, start_block, payload, false)
    }

    /// Replace the blocks touched by a partial zero request without turning
    /// any existing all-zero mapping into a hole. Unmapped zeroes stay holes.
    pub fn write_blocks_preserving_zero_mappings(
        &mut self,
        runtime: &PoolRuntime,
        start_block: u64,
        payload: &[u8],
    ) -> Result<()> {
        self.write_blocks_with_zero_mapping_policy(runtime, start_block, payload, true)
    }

    fn write_blocks_with_zero_mapping_policy(
        &mut self,
        runtime: &PoolRuntime,
        start_block: u64,
        payload: &[u8],
        preserve_mapped_zeroes: bool,
    ) -> Result<()> {
        let write = ClassifiedVolumeWrite { payload, nonzero: None, preserve_mapped_zeroes };
        let edit = self.admit_write(runtime, start_block, write, None, &mut None)?;
        self.apply_admitted_edit(edit);
        Ok(())
    }

    /// Plan against private leaves or a known empty map before Pool entry.
    /// A fresh leaf in a committed map still needs live authentication.
    pub fn plan_local_write<'volume, 'data>(
        &'volume mut self,
        start_block: u64,
        write: ClassifiedVolumeWrite<'data>,
    ) -> PlannedLocalVolumeEdit<'volume, 'data> {
        let operation = VolumeEdit::Data(write);
        let planned = self.plan_private_volume_changes(start_block, &operation);
        PlannedLocalVolumeEdit {
            volume: self,
            start_block,
            operation,
            planned,
            refused_claim: None,
        }
    }

    /// Plan bounded zero or discard against the same authenticated private maps.
    pub fn plan_local_zero(
        &mut self, start_block: u64, block_count: u64,
    ) -> PlannedLocalVolumeEdit<'_, 'static> {
        self.plan_local_range_zero(start_block, block_count, false, ClassifiedVolumeWrite::SMALL_BLOCKS)
    }

    /// Plan a Linux no-unmap zeroout without turning holes into allocations.
    pub fn plan_local_zero_mapped(
        &mut self, start_block: u64, block_count: u64,
    ) -> PlannedLocalVolumeEdit<'_, 'static> {
        self.plan_local_range_zero(start_block, block_count, true, ClassifiedVolumeWrite::SMALL_BLOCKS)
    }

    /// Plan local zero or discard up to the carrier's existing write limit.
    pub fn plan_bounded_local_zero(
        &mut self, start_block: u64, block_count: u64, preserve_mappings: bool,
    ) -> PlannedLocalVolumeEdit<'_, 'static> {
        self.plan_local_range_zero(start_block, block_count, preserve_mappings, ClassifiedVolumeWrite::STANDALONE_BLOCKS)
    }

    fn plan_local_range_zero(
        &mut self, start_block: u64, block_count: u64, preserve_mappings: bool, limit: usize,
    ) -> PlannedLocalVolumeEdit<'_, 'static> {
        let operation = VolumeEdit::Zero { count: block_count, preserve_mappings, bounded: block_count <= limit as u64 };
        let planned = self.plan_private_volume_changes(start_block, &operation);
        PlannedLocalVolumeEdit {
            volume: self,
            start_block,
            operation,
            planned,
            refused_claim: None,
        }
    }

    fn plan_private_volume_changes<'data>(
        &self, start_block: u64, operation: &VolumeEdit<'data>,
    ) -> Option<PrivateVolumeChanges<'data>> {
        let vacant = volume_ranges::DirtyLeaf::default();
        let planned: Vec<_> = self.bounded_leaf_ranges(start_block, operation.bounded_block_count()?)?.into_iter()
            .filter(|range| range.count != 0)
            .filter_map(|range| {
                let leaf = self.dirty_ranges.get(&range.index)
                    .or_else(|| self.root.map_root.is_none().then_some(&vacant))?;
                let changes = plan_volume_leaf_changes(
                    leaf, range.start, range.count, range.consumed, operation,
                );
                Some((range.index, changes, None))
            }).collect();
        (!planned.is_empty()).then_some(planned)
    }

    fn bounded_leaf_ranges(&self, start_block: u64, block_count: u64) -> Option<[VolumeLeafRange; 2]> {
        use volume_ranges::{BLOCK, BLOCKS};
        if self.export_pin.is_none()
            || self.root.geometry.block_size_bytes as usize != BLOCK
            || !(1..=ClassifiedVolumeWrite::STANDALONE_BLOCKS.min(BLOCKS as usize) as u64).contains(&block_count)
            || self.check_range(start_block, block_count).is_err()
        {
            return None;
        }
        let count = block_count as usize;
        let index = start_block / u64::from(BLOCKS);
        let start = (start_block % u64::from(BLOCKS)) as u16;
        let first = count.min(usize::from(BLOCKS - start));
        let second = count - first;
        Some([
            VolumeLeafRange { index, start, consumed: 0, count: first },
            VolumeLeafRange { index: index + 1, start: 0, consumed: first, count: second },
        ])
    }

    fn admit_write<'a>(
        &mut self,
        runtime: &PoolRuntime,
        start_block: u64,
        write: ClassifiedVolumeWrite<'a>,
        planned: Option<PrivateVolumeChanges<'a>>,
        refused_claim: &mut Option<u64>,
    ) -> Result<AdmittedVolumeEdit<'a>> {
        if self.export_read_only() {
            return Err(PoolRuntimeError::InvalidVolume("volume export is read-only"));
        }
        runtime.ensure_writable_owner("volume write")?;
        let payload = write.payload;
        let block_size = usize::try_from(self.root.geometry.block_size_bytes)
            .map_err(|_| PoolRuntimeError::Bounds)?;
        if payload.is_empty() || payload.len() % block_size != 0 {
            return Err(PoolRuntimeError::InvalidVolume(
                "write payload must contain whole nonempty blocks",
            ));
        }
        let block_count =
            u64::try_from(payload.len() / block_size).map_err(|_| PoolRuntimeError::Bounds)?;
        self.check_range(start_block, block_count)?;
        let offset = start_block
            .checked_mul(block_size as u64)
            .ok_or(PoolRuntimeError::Bounds)?;
        self.claim.check_owner(runtime, self.dataset_id)?;
        self.admit_edit(runtime, offset, payload.len(), VolumeEdit::Data(write), planned, refused_claim)
    }

    pub fn zero_blocks(
        &mut self,
        runtime: &PoolRuntime,
        start_block: u64,
        block_count: u64,
    ) -> Result<()> {
        self.apply_range_zero(runtime, start_block, block_count, false)
    }

    fn apply_range_zero(
        &mut self, runtime: &PoolRuntime, start_block: u64, block_count: u64,
        preserve_mappings: bool,
    ) -> Result<()> {
        if let Some(edit) = self.admit_zero(runtime, start_block, block_count, preserve_mappings, None, &mut None)? {
            self.apply_admitted_edit(edit);
        }
        Ok(())
    }

    fn admit_zero<'a>(
        &mut self, runtime: &PoolRuntime, start_block: u64, block_count: u64,
        preserve_mappings: bool, planned: Option<PrivateVolumeChanges<'a>>, refused_claim: &mut Option<u64>,
    ) -> Result<Option<AdmittedVolumeEdit<'a>>> {
        if self.export_read_only() {
            return Err(PoolRuntimeError::InvalidVolume("volume export is read-only"));
        }
        runtime.ensure_writable_owner("volume zero or discard")?;
        self.check_range(start_block, block_count)?;
        let size = u64::from(self.root.geometry.block_size_bytes);
        let offset = start_block
            .checked_mul(size)
            .ok_or(PoolRuntimeError::Bounds)?;
        let len = usize::try_from(
            block_count
                .checked_mul(size)
                .ok_or(PoolRuntimeError::Bounds)?,
        )
        .map_err(|_| PoolRuntimeError::Bounds)?;
        self.claim.check_owner(runtime, self.dataset_id)?;
        if len == 0 {
            return Ok(None);
        }
        let operation = VolumeEdit::Zero { count: block_count, preserve_mappings, bounded: false };
        self.admit_edit(runtime, offset, len, operation, planned, refused_claim).map(Some)
    }

    /// Authenticate mappings and reserve the successor's append cost before
    /// changing any visible bytes. No fallible work follows a successful claim.
    fn admit_edit<'a>(
        &mut self,
        runtime: &PoolRuntime,
        offset: u64,
        len: usize,
        operation: VolumeEdit<'a>,
        planned: Option<PrivateVolumeChanges<'a>>,
        refused_claim: &mut Option<u64>,
    ) -> Result<AdmittedVolumeEdit<'a>> {
        use volume_ranges::{BLOCK, BLOCKS};
        let mut next_bytes = self.range_append_bytes;
        let old = self.dirty_window.bytes();
        let mut retained = old;
        let mut peak = old;
        let mut paths = self.dirty_ranges.len() as u64;
        let mut planned = planned.into_iter().flatten().peekable();
        let mut ordinal = offset / BLOCK as u64;
        let mut consumed = 0;
        let mut leaves = Vec::new();
        while consumed < len {
            let index = ordinal / u64::from(BLOCKS);
            let start = (ordinal % u64::from(BLOCKS)) as u16;
            let count = usize::from(BLOCKS - start).min((len - consumed) / BLOCK);
            let existing = self.dirty_ranges.get(&index);
            let entry = planned.next_if(|(leaf, _, _)| *leaf == index);
            let (changes, captured) = entry.map_or((None, None), |(_, changes, captured)| (Some(changes), captured));
            let fresh = match (existing, captured) {
                (Some(_), _) => volume_ranges::DirtyLeaf::default(),
                (None, Some(leaf)) => leaf,
                (None, None) if self.root.map_root.is_none() => volume_ranges::DirtyLeaf::default(),
                #[cfg(target_os = "linux")]
                (None, None) if !runtime.publisher.idle() => return Err(PoolRuntimeError::volume_selector_busy()),
                (None, None) => decode_fresh_volume_leaf(self.load_fresh_leaf_bytes(runtime.pool(), index)?)?,
            };
            let changes = changes.unwrap_or_else(|| {
                plan_volume_leaf_changes(
                    existing.unwrap_or(&fresh), start, count, consumed / BLOCK, &operation,
                )
            });
            // Exactly the order of apply_admitted_edit, including transient
            // growth when a write first fills a hole and then cancels data.
            let charge = |edits: usize| -> u64 {
                if edits == 0 { return 0; }
                // A tombstone consumes an edit slot too. Neither count
                // exceeds BLOCKS; a leaf has at most one span per block.
                (edits * BLOCK + usize::from(changes.base_spans) * std::mem::size_of::<volume_ranges::Span>()) as u64
            };
            let others = retained.checked_sub(charge(changes.before.0)).ok_or(PoolRuntimeError::InvalidPayloadClaim)?;
            peak = peak.max(others.checked_add(charge(usize::from(changes.peak_edits))).ok_or(PoolRuntimeError::Bounds)?);
            retained = others.checked_add(charge(changes.after.0)).ok_or(PoolRuntimeError::Bounds)?;
            next_bytes = self.volume_leaf_append_bound(runtime, next_bytes, &changes)?;
            let edited = changes.after.0 != 0;
            paths = paths
                .checked_sub(u64::from(existing.is_some()))
                .and_then(|n| n.checked_add(u64::from(edited)))
                .ok_or(PoolRuntimeError::Bounds)?;
            leaves.push(VolumeLeafEdit { index, fresh, changes: changes.blocks, edited });
            ordinal += count as u64;
            consumed += count * BLOCK;
        }
        debug_assert!(planned.next().is_none());
        let next = next_bytes.checked_add(self.commit_bound(runtime, paths)?).ok_or(PoolRuntimeError::Bounds)?;
        let floor = runtime.volume_write_file_floor()?;
        if !self.dirty_window.try_grow_to(peak) {
            return Err(PoolRuntimeError::DirtyWindowFull);
        }
        if let Err(error) = self.claim.resize(runtime, floor, next, len as u64, next != 0) {
            self.dirty_window.release_to(old);
            if matches!(error, PoolRuntimeError::PhysicalNoSpace { .. }) {
                *refused_claim = Some(next);
            }
            return Err(error);
        }
        let staged_discard = matches!(operation, VolumeEdit::Zero { preserve_mappings: false, .. })
            && leaves.iter().any(|leaf| leaf.changes.iter().any(|(_, keep, bytes)| *keep && bytes.is_none()));
        Ok(AdmittedVolumeEdit { leaves, retained, append_bytes: next_bytes, staged_discard })
    }

    fn load_fresh_leaf_bytes(&self, pool: &Pool, index: u64) -> Result<Option<Vec<u8>>> {
        lookup_volume_map(pool, self.root.map_root, self.root.geometry.map_level(), index)?
            .map(|reference| load_immutable_ref(pool, reference)).transpose()
    }

    fn volume_leaf_append_bound(
        &self, runtime: &PoolRuntime, bytes: u64, changes: &VolumeLeafChanges<'_>,
    ) -> Result<u64> {
        let limit = self.payload_limit(runtime);
        let cost = |(edits, payloads), hole_spans| -> Result<u64> {
            volume_ranges::DirtyLeaf::append_bytes(edits, payloads, usize::from(changes.base_spans), limit, hole_spans)
                .try_fold(0u64, |a, b| {
                    a.checked_add(runtime.pool.data_object_append_cost(b)?)
                        .ok_or(PoolRuntimeError::Bounds)
                })
        };
        let old = cost(changes.before, changes.hole_spans[0])?;
        let next = cost(changes.after, changes.hole_spans[1])?;
        bytes.checked_sub(old).and_then(|b| b.checked_add(next)).ok_or(PoolRuntimeError::Bounds)
    }

    fn apply_admitted_edit(&mut self, edit: AdmittedVolumeEdit<'_>) {
        for VolumeLeafEdit { index, fresh, changes, edited } in edit.leaves {
            if !edited {
                self.dirty_ranges.remove(&index);
                continue;
            }
            let leaf = self.dirty_ranges.entry(index).or_insert(fresh);
            for (block, keep, bytes) in changes {
                if keep {
                    leaf.edits.insert(block, bytes.map(Box::<[u8]>::from));
                } else {
                    leaf.edits.remove(&block);
                }
            }
        }
        self.dirty_window.release_to(edit.retained);
        self.range_append_bytes = edit.append_bytes;
        self.staged_discard |= edit.staged_discard;
    }

    /// Bound every changed map level and both roots without scanning the map
    /// or the dirty set. Keep the existing replicated admission price.
    fn commit_bound(&self, runtime: &PoolRuntime, paths: u64) -> Result<u64> {
        let replicated = runtime
            .root
            .replicated_volume
            .is_some_and(|binding| binding.dataset == self.dataset_id);
        if paths == 0 && !replicated {
            return Ok(0);
        }
        let cost = |bytes| {
            runtime
                .pool
                .data_object_append_cost(bytes)
                .map_err(PoolRuntimeError::Store)
        };
        let mut n = self
            .root
            .geometry
            .capacity_bytes
            .div_ceil(VOLUME_CHUNK_SIZE as u64);
        let mut map = 0u64;
        for _ in 0..=self.root.geometry.map_level() {
            let size = volume_map_encoded_len(n.min(256));
            n = n.div_ceil(256);
            // prepare_volume_map groups all edits in each child before emitting
            // its parent once. There cannot be more parents than this level has.
            let nodes = if replicated { paths } else { paths.min(n) };
            let level = cost(size)?
                .checked_mul(nodes)
                .ok_or(PoolRuntimeError::Bounds)?;
            map = map.checked_add(level).ok_or(PoolRuntimeError::Bounds)?;
        }
        let volume_root = cost((VOLUME_ROOT_PAYLOAD_LEN + CHECKSUM_LEN) as u64)?;
        let pool_root = runtime.canonical_root_append_cost();
        let receipt = if replicated {
            cost(replicated_volume::record_size())?
        } else {
            0
        };
        map.checked_add(volume_root)
            .and_then(|p| p.checked_add(pool_root))
            .and_then(|p| p.checked_add(receipt))
            .ok_or(PoolRuntimeError::Bounds)
    }

    /// Commit dirty payloads, immutable map nodes, the volume root, then the
    /// canonical Pool root. A stale handle or a non-export handle competing
    /// with the active export is refused before it writes.
    pub fn flush(&mut self, runtime: &mut PoolRuntime) -> Result<()> {
        self.flush_inner(
            runtime,
            None,
            None,
            LocalVolumePublication::ORDINARY,
            &mut || {},
        )
    }

    /// The standalone block owner services named raw inventory retirement
    /// before admitting writes and during idle turns. Its bounded shared
    /// mirror flush can leave canonical history with those inventories.
    pub fn flush_standalone(&mut self, runtime: &mut PoolRuntime) -> Result<()> {
        self.flush_inner(
            runtime,
            None,
            None,
            LocalVolumePublication::STANDALONE,
            &mut || {},
        )
    }

    /// Try one bounded publication for two already-ready, disjoint local exports.
    /// A clean decline writes nothing; each caller retains its dirty state and
    /// obtains its own result from the serial flush path.
    pub fn try_flush_standalone_pair(
        &mut self,
        other: &mut Self,
        runtime: &mut PoolRuntime,
    ) -> Result<bool> {
        self.try_flush_standalone_pair_with(other, runtime, &mut None, &mut None)
    }

    fn try_flush_standalone_pair_with(
        &mut self,
        other: &mut Self,
        runtime: &mut PoolRuntime,
        left_pack: &mut Option<PreparedVolumeObjects>,
        right_pack: &mut Option<PreparedVolumeObjects>,
    ) -> Result<bool> {
        if !self.can_prepare_local_flush_pair(other)
            || runtime.root.replicated_volume.is_some()
            || runtime.standalone_checkpoint_closed()
            || !runtime.can_protect_coupled_raw_root()
        {
            return Ok(false);
        }
        // Pre-write failures belong to the individual request. Decline the
        // pair instead of fanning out a bad predecessor or clean refusal.
        for volume in [&*self, &*other] {
            if volume.check_flush_predecessor(runtime, false).is_err()
                || volume.check_dirty_flush_capacity(runtime).is_err()
            {
                return Ok(false);
            }
        }
        for (volume, pack) in [(&*self, &mut *left_pack), (&*other, &mut *right_pack)] {
            if !matches!(pack, Some(PreparedVolumeObjects { successor: PreparedVolumeSuccessor::Ready(_), .. })) {
                let Ok((encoded, objects)) = volume.prepare_dirty_successor(runtime, pack.take()) else {
                    return Ok(false);
                };
                *pack = Some(PreparedVolumeObjects { successor: PreparedVolumeSuccessor::Ready(encoded), objects });
            }
        }
        let (Some(PreparedVolumeObjects { successor: PreparedVolumeSuccessor::Ready(left), objects: left_objects }),
             Some(PreparedVolumeObjects { successor: PreparedVolumeSuccessor::Ready(right), objects: right_objects })) =
            (left_pack.as_ref(), right_pack.as_ref()) else { unreachable!("ready pair successors"); };
        let Ok(mut next) = runtime.next_dataset_root(left.reference) else { return Ok(false); };
        next.dataset_roots.insert(right.reference.dataset_id, right.reference);
        if runtime.check_root_for_selection(&mut next).is_err() {
            return Ok(false);
        }
        let len = runtime.quote_dataset_root_replacement(&mut next);
        let mut dependencies = Vec::with_capacity(left_objects.len() + right_objects.len() + 2);
        dependencies.extend(
            left_objects
                .iter()
                .chain(right_objects)
                .map(|(key, bytes)| (*key, bytes.as_slice())),
        );
        dependencies.extend([
            (left.reference.object_key, left.bytes.as_slice()),
            (right.reference.object_key, right.bytes.as_slice()),
        ]);
        let budget = self.claim.reserved_bytes() + other.claim.reserved_bytes();
        let Some(peers) = runtime.pending_payload.protected_turn_floor()
            .and_then(|bytes| bytes.checked_sub(budget)) else { return Ok(false); };
        let Ok(floor) = runtime.volume_write_file_floor() else { return Ok(false) };
        let Some(protected) = peers.checked_add(floor) else { return Ok(false) };
        let cost = (|| {
            dependencies.iter().try_fold(
                runtime.pool.data_object_append_cost(len as u64)?,
                |sum, (_, bytes)| {
                    sum.checked_add(runtime.pool.data_object_append_cost(bytes.len() as u64)?)
                        .ok_or(StoreError::NoSpace)
                },
            )
        })();
        if !cost.is_ok_and(|bytes| bytes <= budget) {
            return Ok(false);
        }
        if runtime.pool.checkpoint_needs_receipt_refill(dependencies.len()) {
            match runtime.refill_standalone_checkpoint_receipts(&dependencies, len, protected) {
                Err(error @ PoolRuntimeError::PublicationOutcomeUncertain(_)) => return Err(error),
                Err(_) => return Ok(false),
                Ok(()) => {},
            }
        }
        match runtime.try_select_shared_checkpoint(
            &mut next, len, &dependencies, CheckpointBudget::Combined(protected),
            // The standalone owner already services named inventory retirement.
            runtime.pool.has_complete_raw_protection_mirror(),
            &mut || {},
        ) {
            Ok(SharedIssue::Selected) => runtime.finish_root_publication(next, len, true)?,
            Err(error @ PoolRuntimeError::PublicationOutcomeUncertain(_)) => return Err(error),
            Ok(SharedIssue::Unfunded | SharedIssue::Declined) | Err(_) => return Ok(false), // No checkpoint write started.
        }
        for (volume, pack) in [(self, left_pack), (other, right_pack)] {
            let Some(PreparedVolumeObjects { successor: PreparedVolumeSuccessor::Ready(encoded), .. }) = pack.take() else {
                unreachable!("selected pair successor");
            };
            volume.accept_dirty_successor(runtime, encoded.root, encoded.reference);
        }
        Ok(true)
    }

    /// Keep disjoint mounted read views only during a clean raw barrier.
    /// Errors withdraw admission; the Pool decides whether the verified
    /// selector pair covers the final barrier.
    pub fn flush_local_with_withdrawal(
        &mut self,
        runtime: &mut PoolRuntime,
        inventory_retirement_active: bool,
        withdraw: &mut dyn FnMut(),
    ) -> Result<()> {
        if self.export_pin.is_none()
            || !self.dirty_ranges.is_empty()
            || !runtime.pool().full_sync_only_barriers_raw_member()
        {
            withdraw();
        }
        self.flush_inner(
            runtime,
            None,
            None,
            LocalVolumePublication::mounted(inventory_retirement_active),
            &mut || {},
        )
        .inspect_err(|_| withdraw())
    }

    /// A new clean barrier waits for an older standalone reservation.
    #[must_use]
    pub fn clean_flush_waits_for_checkpoint(&self, runtime: &PoolRuntime) -> bool {
        self.dirty_ranges.is_empty() && runtime.standalone_checkpoint_closed()
    }

    const MAX_FLUSH_LEAVES: usize = 8;

    fn has_bounded_flush_leaves(&self) -> bool {
        (1..=Self::MAX_FLUSH_LEAVES).contains(&self.dirty_ranges.len()) && self.root.generation != u64::MAX
    }

    /// An actual local export can settle its acknowledged writes between
    /// queue batches. A plain private handle has no background publisher.
    #[must_use]
    pub fn pressure_writeback_due(&self) -> bool {
        self.export_pin.is_some() && self.dirty_window.writeback_due()
    }

    /// A busy export checks the owner at most once per observed request.
    /// An empty poll can retry after a transient refusal on the same root.
    #[must_use]
    pub fn take_mounted_writeback_turn(&mut self, idle: bool) -> bool {
        if self.dirty_ranges.is_empty() {
            return false;
        }
        let Some(pin) = &mut self.export_pin else { return false; };
        let generation = pin.owner.writeback_generation.load(Ordering::Relaxed);
        let notified = pin.observed_writeback != generation;
        pin.observed_writeback = generation;
        (idle || notified) && self.fits_mounted_writeback()
    }

    const MAX_MIRROR_DEPENDENCIES: usize = 32;

    /// Scheduling only. Keep the small cases and allow one chunk of edits
    /// across the same bounded map. The owner still funds the whole graph.
    fn fits_mounted_writeback(&self) -> bool {
        self.can_prepare_local_flush()
            || (self.has_bounded_flush_leaves()
                && self.local_flush_map_fits(self.root.geometry.map_level())
                && (self.claim.reserved_bytes() <= tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES
                    || self.fits_guarded_volume_graph()))
    }

    // Charge holes as payload, round each leaf separately and reserve the
    // full descendant budget plus map and volume roots. No payload walk.
    fn fits_guarded_volume_graph(&self) -> bool {
        Self::guarded_counts_fit(self.dirty_ranges.values().map(|leaf| leaf.edits.len()))
    }

    fn guarded_counts_fit(counts: impl Iterator<Item = usize>) -> bool {
        let mut edits = 0;
        let mut objects = PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS + 2;
        for (index, count) in counts.enumerate() {
            edits += count;
            objects += 1 + count.div_ceil(volume_ranges::PAYLOAD_BLOCKS);
            if index >= Self::MAX_FLUSH_LEAVES || edits > usize::from(volume_ranges::BLOCKS)
                || objects > Self::MAX_MIRROR_DEPENDENCIES
            {
                return false;
            }
        }
        true
    }

    /// Whether this handle can prepare its current image without the Pool.
    #[must_use]
    pub fn can_prepare_local_flush(&self) -> bool {
        const MAX_WIDE_BASE_SPANS: usize = 64;
        const MAX_WIDE_EDITS: usize = 64;
        if !self.has_bounded_flush_leaves() {
            return false;
        }
        let edits = self.dirty_ranges.values().map(|dirty| dirty.edits.len()).sum::<usize>();
        let spans_fit = || self.dirty_ranges.values().map(|dirty| dirty.base.len()).sum::<usize>()
            <= MAX_WIDE_BASE_SPANS;
        if edits <= volume_ranges::PAYLOAD_BLOCKS {
            return self.dirty_ranges.len() <= 5 || spans_fit();
        }
        // Tombstones count toward map work but not the payload allocation.
        edits <= MAX_WIDE_EDITS && spans_fit()
            && self.dirty_ranges.values()
                .flat_map(|dirty| dirty.edits.values())
                .filter(|data| data.is_some())
                .nth(volume_ranges::PAYLOAD_BLOCKS).is_none()
    }

    #[must_use]
    pub fn can_capture_local_flush_map(&self) -> bool {
        self.root.map_root.is_some() && self.local_flush_map_fits(self.root.geometry.map_level())
    }

    // Each distinct ancestor prefix can require one node below the root,
    // whether authenticated from the predecessor or encoded for the successor.
    fn local_flush_map_fits(&self, level: u8) -> bool {
        let budget = PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS;
        if level <= 1 { self.dirty_ranges.len() <= budget } else { self.local_flush_map_fits_budget(level, budget) }
    }

    fn local_flush_map_fits_budget(&self, level: u8, budget: usize) -> bool {
        let mut nodes = 0;
        for depth in 1..=level {
            let mut last = None;
            for &leaf in self.dirty_ranges.keys() {
                let prefix = Some(leaf >> (8 * depth));
                if last != prefix {
                    nodes += 1;
                    if nodes > budget {
                        return false;
                    }
                    last = prefix;
                }
            }
        }
        true
    }

    /// Whether a published predecessor fits the bounded two-path pin.
    /// A pin still requires a supported live member and preparation credit.
    pub fn can_pin_two_path_flush_map(&self) -> bool {
        let level = self.root.geometry.map_level();
        if self.root.map_root.is_none() || level > PreparedMemberNodeWalk::MAX_PATH_LEVEL {
            return false;
        }
        if level == 0 {
            return true;
        }
        let mut prefixes = self.dirty_ranges.keys().map(|leaf| leaf & !0xff);
        let Some(first) = prefixes.next() else { return false; };
        let Some(second) = prefixes.find(|&prefix| prefix != first) else { return true; };
        prefixes.all(|prefix| prefix == second)
    }

    /// Select a bounded published map without reading member bytes.
    /// If this refuses, the caller retains its existing guarded fallback.
    pub fn pin_local_flush_map(&self, runtime: &PoolRuntime) -> Result<Option<PinnedLocalFlushMap>> {
        let limit = PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS;
        let Some(plan) = self.plan_local_flush_map(runtime, limit)? else { return Ok(None); };
        let walk = runtime.pool().prepare_published_member_node_walk(plan.map.object_key, plan.map.digest);
        Ok(walk.ok().flatten().map(|walk| PinnedLocalFlushMap { plan, walk: LocalFlushMapRead::Singleton(walk) }))
    }

    /// Verify a bounded map on a singleton or complete raw mirror. The
    /// caller must already own the preparation credit for its pack.
    pub fn pin_coupled_local_flush_map(&self, runtime: &PoolRuntime) -> Result<Option<PinnedLocalFlushMap>> {
        if runtime.can_protect_ordinary_root() {
            return self.pin_local_flush_map(runtime);
        }
        if !runtime.can_protect_coupled_raw_root() {
            return Ok(None);
        }
        let limit = PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS;
        let Some(plan) = self.plan_local_flush_map(runtime, limit)? else { return Ok(None); };
        let walk = runtime.pool().prepare_mirror_map_pair([Some((plan.map.object_key, plan.map.digest)), None]);
        Ok(walk.ok().flatten().map(|walk| PinnedLocalFlushMap { plan, walk: LocalFlushMapRead::Mirror(walk) }))
    }

    /// Select both authoritative map references under the same owner, then
    /// borrow one generation slot per member.
    /// Either declined side can fall back alone.
    pub fn pin_local_flush_map_pair(&self, other: &Self, runtime: &PoolRuntime) -> Option<PinnedLocalFlushMapPair> {
        let singleton = runtime.can_protect_ordinary_root();
        let limit = PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS;
        let plans = [self, other].map(|volume| volume.plan_local_flush_map(runtime, limit).ok().flatten());
        let maps = std::array::from_fn(|side| plans[side].as_ref().map(|p| (p.map.object_key, p.map.digest)));
        let walks = if singleton {
            LocalFlushMapPairRead::Singleton(runtime.pool().prepare_published_member_map_pair(maps).ok().flatten()?)
        } else {
            LocalFlushMapPairRead::Mirror(runtime.pool().prepare_mirror_map_pair(maps).ok().flatten()?)
        };
        Some(PinnedLocalFlushMapPair { plans, walks })
    }

    fn plan_local_flush_map_view(&self, runtime: &PoolRuntime, limit: usize) -> Option<LocalFlushMapPlan> {
        if !self.can_prepare_local_flush() {
            return None;
        }
        let map = self.root.map_root?;
        let level = self.root.geometry.map_level();
        let mut budget = 0;
        let mut paths = [None; PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS];
        if level != 0 {
            if level > PreparedMemberNodeWalk::MAX_PATH_LEVEL {
                return None;
            }
            // Count dirty prefixes even when the committed edge may be absent.
            let mut selected = paths.iter_mut();
            let mut last = None;
            for prefix in self.dirty_ranges.keys().map(|leaf| leaf & !0xff) {
                if last != Some(prefix) {
                    let Some(slot) = selected.next() else { return None; };
                    *slot = Some(prefix);
                    last = Some(prefix);
                }
            }
            budget = if paths[2].is_none() {
                PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS
            } else {
                PreparedMemberNodeWalk::MAX_FLUSH_DESCENDANTS
            };
            budget = budget.min(limit);
            if !self.local_flush_map_fits_budget(level, budget) {
                return None;
            }
        }
        Some(LocalFlushMapPlan {
            owner: Arc::clone(&runtime.pending_payload), root: self.committed_reference,
            map, level, budget, paths,
        })
    }

    fn plan_local_flush_map(&self, runtime: &PoolRuntime, limit: usize) -> Result<Option<LocalFlushMapPlan>> {
        let plan = self.plan_local_flush_map_view(runtime, limit);
        if plan.is_some() { self.check_flush_predecessor(runtime, false)?; }
        Ok(plan)
    }

    /// Authenticate the root and only the touched paths before
    /// the caller releases the Pool to pack and encode the update.
    pub fn capture_local_flush_map(&mut self, runtime: &PoolRuntime) -> Result<CapturedLocalMapFlush<'_>> {
        if !self.can_prepare_local_flush() || !self.can_capture_local_flush_map() {
            return Err(PoolRuntimeError::InvalidVolume("flush requires a bounded committed map"));
        }
        self.check_flush_predecessor(runtime, false)?;
        self.check_dirty_flush_capacity(runtime)?;
        let level = self.root.geometry.map_level();
        let reference = self.root.map_root.expect("committed volume map");
        let node = load_volume_map_node(runtime.pool(), reference, level)?;
        let mut children = Vec::new();
        if level != 0 {
            let indices: Vec<_> = self.dirty_ranges.keys().copied().collect();
            capture_volume_map_paths(runtime.pool(), &node, &indices, &mut children)?;
        }
        Ok(CapturedLocalMapFlush { volume: self, node, children, map_predecessor: None, packed: None })
    }

    /// Bound both exports before preparing a ready pair without the owner.
    #[must_use]
    pub fn can_prepare_local_flush_pair(&self, other: &Self) -> bool {
        self.dataset_id != other.dataset_id
            && self.can_offer_standalone_flush_pair()
            && other.can_offer_standalone_flush_pair()
    }

    /// Reject requests that cannot use the ready slot based on their export
    /// alone. A joint publication still needs the live owner's checks.
    #[must_use]
    pub fn can_offer_standalone_flush_pair(&self) -> bool {
        self.export_pin.is_some()
            && !self.export_read_only()
            && self.can_prepare_local_flush()
            && (self.can_pin_two_path_flush_map() || self.local_flush_map_fits(self.root.geometry.map_level()))
    }

    /// An empty predecessor needs no member reads before preparing its map.
    pub fn has_empty_flush_map(&self) -> bool {
        self.root.map_root.is_none()
    }

    /// Pack bounded edits across at most eight local leaves without touching the
    /// Pool. An empty predecessor needs no map reads, so a successor map
    /// within the node budget and its semantic object can both be encoded here.
    /// No append space, receipts, or root are selected here.
    pub fn prepare_local_flush(&mut self) -> Option<PreparedLocalVolumeFlush<'_>> {
        let prepared = self.pack_local_flush()?;
        Some(PreparedLocalVolumeFlush { volume: self, prepared, map_predecessor: None })
    }

    pub fn park_standalone_flush(self, pack: bool) -> ParkedLocalVolumeFlush {
        let packed = if pack { self.pack_local_flush() } else { None };
        ParkedLocalVolumeFlush { volume: self, packed, returned: None }
    }

    fn pack_local_flush(&self) -> Option<PreparedVolumeObjects> {
        if !self.can_prepare_local_flush() {
            return None;
        }
        let generation = next_generation(self.root.generation).ok()?;
        let mut objects = Vec::new();
        let edits = self.pack_dirty_leaves(generation, volume_ranges::PAYLOAD_BLOCKS, &mut objects);
        let level = self.root.geometry.map_level();
        let successor = if self.root.map_root.is_none() && self.local_flush_map_fits(level) {
            // With no committed predecessor there are no old children to load.
            // Reuse the same bottom-up encoder without access to the Pool.
            let map_root = prepare_volume_map(
                &mut VolumeMapSource::Captured(Vec::new()), self.dataset_id, None, level, &edits, &mut objects,
            ).ok()?;
            PreparedVolumeSuccessor::Ready(self.encode_successor(generation, map_root))
        } else {
            PreparedVolumeSuccessor::Leaves(edits)
        };
        Some(PreparedVolumeObjects { successor, objects })
    }

    fn check_flush_predecessor(&self, runtime: &PoolRuntime, replicated: bool) -> Result<()> {
        runtime.ensure_writable_owner("volume flush")?;
        self.check_volume_predecessor(runtime, replicated)
    }

    /// Authentication shared by the private edit and flush. Publication
    /// also requires the idle publisher; only the private edit can use
    /// the remaining balance of an already posted filesystem cut.
    fn check_volume_predecessor(&self, runtime: &PoolRuntime, replicated: bool) -> Result<()> {
        if replicated
            != runtime
                .root
                .replicated_volume
                .is_some_and(|b| b.dataset == self.dataset_id)
        {
            return Err(PoolRuntimeError::InvalidVolume(
                "replicated volume requires the voter quorum",
            ));
        }
        // The Pool fence applies before either the clean barrier or a publish.
        if self.export_read_only() {
            return Err(PoolRuntimeError::InvalidVolume("volume export is read-only"));
        }
        self.claim.check_owner(runtime, self.dataset_id)?;
        match &self.export_pin {
            Some(pin)
                if pin.dataset_id == self.dataset_id
                    && Arc::ptr_eq(&pin.owner, &runtime.active_volume_exports) => {}
            Some(_) => return Err(PoolRuntimeError::StaleVolumeHandle(self.dataset_id)),
            None => runtime.ensure_volume_not_exported(
                self.dataset_id,
                "publishing through another volume handle",
            )?,
        }
        let current = runtime
            .dataset_root(self.dataset_id)
            .ok_or(PoolRuntimeError::MissingRoot(self.dataset_id))?;
        if current != self.committed_reference {
            return Err(PoolRuntimeError::StaleVolumeHandle(self.dataset_id));
        }
        Ok(())
    }

    fn needs_guarded_mirror_plan(&self, runtime: &PoolRuntime, publication: LocalVolumePublication) -> bool {
        !publication.standalone && self.export_pin.is_some()
            && runtime.root.replicated_volume.is_none()
            && self.has_bounded_flush_leaves()
            && self.local_flush_map_fits(self.root.geometry.map_level())
            && self.fits_guarded_volume_graph()
    }

    fn flush_inner(
        &mut self,
        runtime: &mut PoolRuntime,
        replicated: Option<CommittedVolumeWrite>,
        prepared: Option<PreparedVolumeObjects>,
        publication: LocalVolumePublication,
        before_unscoped: &mut dyn FnMut(),
    ) -> Result<()> {
        self.check_flush_predecessor(runtime, replicated.is_some())?;
        if self.dirty_ranges.is_empty() {
            if let Some(write) = replicated {
                // A zero write to a hole still needs an exact durable receipt.
                self.claim.check_flush(runtime)?;
                runtime.publish_replicated_volume_root(
                    self.committed_reference,
                    &encode_volume_root(&self.root),
                    write,
                    &[],
                )?;
                self.claim.clear();
            } else {
                runtime.finish_clean_volume_sync()?;
            }
            return Ok(());
        }

        self.check_dirty_flush_capacity(runtime)?;
        let batch = replicated.is_none()
            && runtime.pool.redundancy_policy() == (PoolRedundancyPolicy::Replicated { copies: 1 })
            && !runtime.root.member_next_records.is_empty();
        let (encoded, objects) = self.prepare_dirty_successor(runtime, prepared)?;
        let EncodedVolumeRoot { root, reference, bytes } = encoded;
        let mirror_batch = replicated.is_none()
            && runtime.external_mutation_deadline.is_none()
            && objects.len() < Self::MAX_MIRROR_DEPENDENCIES
            && runtime.pool.has_complete_raw_protection_mirror()
            && (self.needs_guarded_mirror_plan(runtime, publication)
                || (runtime.pool.properties().low_watermark_bytes == 0
                    && objects.iter().try_fold(bytes.len(), |sum, (_, bytes)| sum.checked_add(bytes.len()))
                        .is_some_and(|len| len as u64 <= tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES)));
        let erasure_batch = replicated.is_none()
            && !publication.standalone
            && runtime.may_drain_mounted_volume()
            && objects.len() < Self::MAX_MIRROR_DEPENDENCIES
            && runtime.pool.has_complete_raw_retirement_erasure();
        let unselected = if let Some(write) = replicated {
            before_unscoped();
            runtime.publish_replicated_volume_root(reference, &bytes, write, &objects)?;
            None
        } else if batch || mirror_batch || erasure_batch {
            // Fund and verify all bounded dependencies before selecting the
            // root. A shared barrier is not required for a coupled plan.
            let dependencies = objects.iter().map(|(key, bytes)| (*key, bytes.as_slice()))
                .chain(std::iter::once((reference.object_key, bytes.as_slice())));
            let mut inline = [(ObjectKey::default(), &[][..]); Self::MAX_MIRROR_DEPENDENCIES];
            let wide;
            let dependencies = if objects.len() < inline.len() {
                for (slot, entry) in inline.iter_mut().zip(dependencies) {
                    *slot = entry;
                }
                &inline[..=objects.len()]
            } else {
                wide = dependencies.collect::<Vec<_>>();
                wide.as_slice()
            };
            let protected_data = runtime.pending_payload.protected_turn_floor()
                .and_then(|bytes| bytes.checked_sub(self.claim.reserved_bytes()))
                .ok_or(PoolRuntimeError::Bounds)?;
            if erasure_batch {
                runtime.try_publish_mounted_erasure_volume(reference, dependencies, protected_data, before_unscoped)?
            } else {
                runtime.publish_volume_writeback(reference, dependencies, protected_data, publication, before_unscoped)?;
                None
            }
        } else {
            Some(runtime.next_dataset_root(reference)?)
        };
        if let Some(mut next) = unselected {
            runtime.check_root_for_selection(&mut next)?;
            before_unscoped();
            append_volume_dependencies(&mut runtime.pool, &objects)?;
            runtime.stage_immutable_dependencies(&[(reference.object_key, &bytes)])?;
            runtime.publish_root(next)?;
        }
        self.accept_dirty_successor(runtime, root, reference);
        Ok(())
    }

    fn prepare_dirty_successor(
        &self,
        runtime: &PoolRuntime,
        prepared: Option<PreparedVolumeObjects>,
    ) -> Result<(EncodedVolumeRoot, Vec<(ObjectKey, Vec<u8>)>)> {
        let next_volume_generation = next_generation(self.root.generation)?;
        Ok(
            if let Some(PreparedVolumeObjects {
                successor,
                mut objects,
            }) = prepared
            {
                let encoded = match successor {
                    PreparedVolumeSuccessor::Ready(encoded) => encoded,
                    PreparedVolumeSuccessor::Leaves(edits) => {
                        let map_root = prepare_volume_map(
                            &mut VolumeMapSource::Guarded(runtime.pool()),
                            self.dataset_id,
                            self.root.map_root,
                            self.root.geometry.map_level(),
                            &edits,
                            &mut objects,
                        )?;
                        self.encode_successor(next_volume_generation, map_root)
                    }
                };
                (encoded, objects)
            } else {
                let mut objects = Vec::new();
                let map_root =
                    self.prepare_volume_write(runtime, next_volume_generation, &mut objects)?;
                (
                    self.encode_successor(next_volume_generation, map_root),
                    objects,
                )
            },
        )
    }

    fn accept_dirty_successor(&mut self, runtime: &mut PoolRuntime, root: VolumeRoot, reference: DatasetRootRef) {
        runtime.named_volume_retirement_pending |= std::mem::take(&mut self.staged_discard);
        self.root = root;
        self.committed_reference = reference;
        self.read_pin.advance(reference);
        self.dirty_ranges.clear();
        self.dirty_window.release_to(0);
        self.range_append_bytes = 0;
        self.claim.clear();
    }

    fn check_dirty_flush_capacity(&self, runtime: &PoolRuntime) -> Result<()> {
        if runtime.pending_metadata.is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "pending metadata must publish before volume flush",
            ));
        }
        self.claim.check_flush(runtime)
    }

    fn encode_successor(&self, generation: u64, map_root: Option<ImmutableObjectRef>) -> EncodedVolumeRoot {
        let root = VolumeRoot { generation, map_root, ..self.root.clone() };
        let bytes = encode_volume_root(&root);
        let reference = make_dataset_root_ref(self.dataset_id, DatasetRootKind::Volume, generation, &bytes);
        EncodedVolumeRoot { root, reference, bytes }
    }

    fn payload_limit(&self, runtime: &PoolRuntime) -> usize {
        // Replicated apply must produce the same graph and result digest
        // regardless of the voter version interpreting the committed entry.
        if runtime
            .root
            .replicated_volume
            .is_some_and(|binding| binding.dataset == self.dataset_id)
        {
            usize::from(volume_ranges::BLOCKS)
        } else {
            volume_ranges::PAYLOAD_BLOCKS
        }
    }

    fn prepare_volume_write(
        &self,
        runtime: &PoolRuntime,
        generation: u64,
        objects: &mut Vec<(ObjectKey, Vec<u8>)>,
    ) -> Result<Option<ImmutableObjectRef>> {
        let edits = self.pack_dirty_leaves(generation, self.payload_limit(runtime), objects);
        prepare_volume_map(
            &mut VolumeMapSource::Guarded(runtime.pool()),
            self.dataset_id,
            self.root.map_root,
            self.root.geometry.map_level(),
            &edits,
            objects,
        )
    }

    fn pack_dirty_leaves(
        &self,
        generation: u64,
        limit: usize,
        objects: &mut Vec<(ObjectKey, Vec<u8>)>,
    ) -> Vec<(u64, Option<ImmutableObjectRef>)> {
        let mut edits = Vec::with_capacity(self.dirty_ranges.len());
        let mut runs = Vec::with_capacity(volume_ranges::PAYLOAD_BLOCKS);
        for (&index, dirty) in &self.dirty_ranges {
            let leaf = self.prepare_dirty_leaf(index, dirty, generation, limit, &mut runs, objects);
            edits.push((index, leaf));
        }
        edits
    }

    fn prepare_dirty_leaf(
        &self,
        index: u64,
        dirty: &volume_ranges::DirtyLeaf,
        generation: u64,
        limit: usize,
        runs: &mut Vec<(u16, u16, u16)>,
        objects: &mut Vec<(ObjectKey, Vec<u8>)>,
    ) -> Option<ImmutableObjectRef> {
        use volume_ranges::{BLOCK, Span};
        if dirty.edits.values().all(Option::is_none) {
            let mut spans = Vec::new();
            volume_ranges::visit_hole_slices(&dirty.base, dirty.edits.keys().copied(), |slice| spans.push(slice));
            return prepare_volume_leaf(self.dataset_id, &spans, objects);
        }
        let mut spans = dirty.base.clone();
        let mut holes = dirty
            .edits
            .iter()
            .filter_map(|(&block, data)| data.is_none().then_some(block))
            .peekable();
        while let Some(start) = holes.next() {
            let mut end = start + 1;
            while holes.next_if_eq(&end).is_some() {
                end += 1;
            }
            volume_ranges::replace(&mut spans, start, end, None);
        }
        let mut blocks = dirty
            .edits
            .iter()
            .filter_map(|(&block, data)| data.as_deref().map(|bytes| (block, bytes)));
        let count = blocks.clone().count();
        for (part, object_blocks) in volume_ranges::payload_object_blocks(count, limit).enumerate()
        {
            let mut payload = Vec::with_capacity(object_blocks * BLOCK);
            for (offset, (block, bytes)) in blocks.by_ref().take(object_blocks).enumerate() {
                payload.extend_from_slice(bytes);
                if let Some((_, end, _)) = runs.last_mut().filter(|run| run.1 == block) {
                    *end += 1;
                } else {
                    runs.push((block, block + 1, offset as u16));
                }
            }
            let digest = *blake3::hash(&payload).as_bytes();
            let object_key =
                volume_chunk_key(self.dataset_id, index, generation, part as u16, digest);
            let reference = ImmutableObjectRef { object_key, digest };
            objects.push((object_key, payload));
            for (start, end, offset) in runs.drain(..) {
                volume_ranges::replace(
                    &mut spans,
                    start,
                    end,
                    Some(Span {
                        start,
                        count: end - start,
                        offset,
                        object_blocks: object_blocks as u16,
                        pack_page: None,
                        reference,
                    }),
                );
            }
        }
        prepare_volume_leaf(self.dataset_id, &spans, objects)
    }

    fn supply_volume_edits(&self, chunk: u64, within: usize, output: &mut [u8]) {
        self.export_edits(chunk, within, output.len()).supply(output);
    }

    fn read_chunk_range(
        &self,
        runtime: &PoolRuntime,
        chunk_index: u64,
        within: usize,
        output: &mut [u8],
    ) -> Result<()> {
        if let Some(dirty) = self.dirty_ranges.get(&chunk_index) {
            let view = volume_ranges::LeafView::new(&[], Some(dirty));
            copy_selected_spans(view.clean(within, output.len()), within, output,
                |span| load_volume_span(runtime.pool(), span))?;
            view.supply(within, output);
            return Ok(());
        }
        if let Some(leaf) = lookup_volume_map(
            runtime.pool(),
            self.root.map_root,
            self.root.geometry.map_level(),
            chunk_index,
        )? {
            read_volume_spans(
                runtime.pool(),
                &volume_leaf_spans(runtime.pool(), leaf)?,
                within,
                output,
            )?;
        }
        Ok(())
    }

    fn check_range(&self, start_block: u64, block_count: u64) -> Result<()> {
        let end = start_block
            .checked_add(block_count)
            .ok_or(PoolRuntimeError::Bounds)?;
        if end > self.root.geometry.block_count() {
            return Err(PoolRuntimeError::Bounds);
        }
        Ok(())
    }
}

fn volume_read_only_from_catalog(catalog: &DatasetCatalog, path: &str) -> Result<bool> {
    let local = catalog.get_properties(path)?;
    let mut ancestors = Vec::new();
    let mut cursor = path;
    while let Some((parent, _)) = cursor.rsplit_once('/') {
        ancestors.push(catalog.get_properties(parent)?);
        cursor = parent;
    }
    let refs: Vec<_> = ancestors.iter().collect();
    let access = resolve_access_readonly_for_mount_authority(&local, &refs)
        .map_err(|_| PoolRuntimeError::InvalidVolume("invalid access.readonly property"))?;
    Ok(access.read_only)
}

fn next_generation(current: u64) -> Result<u64> {
    current
        .checked_add(1)
        .ok_or(PoolRuntimeError::CorruptRoot("generation exhausted"))
}

fn snapshot_source_path(path: &str) -> Result<&str> {
    let Some((source, snapshot)) = path.rsplit_once('@') else {
        return Err(PoolRuntimeError::InvalidSnapshot(
            "target must use <dataset>@<snapshot> form",
        ));
    };
    if source.is_empty() || snapshot.is_empty() || source.contains('@') {
        return Err(PoolRuntimeError::InvalidSnapshot(
            "target must name one source dataset and one snapshot",
        ));
    }
    Ok(source)
}

fn volume_snapshot_source_path(path: &str) -> Result<&str> {
    snapshot_source_path(path)
}

fn volume_snapshot_summary(
    path: &str,
    snapshot_id: DatasetId,
    source_path: &str,
    snapshot_root: &SnapshotRoot,
    source_root: &VolumeRoot,
) -> VolumeSnapshotSummary {
    VolumeSnapshotSummary {
        path: path.to_string(),
        snapshot_id,
        source_path: source_path.to_string(),
        source_dataset_id: snapshot_root.source_reference.dataset_id,
        source_kind: snapshot_root.source_reference.kind,
        source_generation: source_root.generation,
        snapshot_generation: snapshot_root.snapshot_generation,
        geometry: source_root.geometry,
    }
}

fn canonical_pool_root_key() -> ObjectKey {
    Pool::canonical_root_key()
}

fn make_dataset_root_ref(
    id: DatasetId,
    kind: DatasetRootKind,
    generation: u64,
    bytes: &[u8],
) -> DatasetRootRef {
    let digest = *blake3::hash(bytes).as_bytes();
    DatasetRootRef {
        dataset_id: id,
        kind,
        object_key: semantic_root_key(id, kind, generation, digest),
        digest,
        semantic_generation: generation,
    }
}

fn semantic_root_key(
    id: DatasetId,
    kind: DatasetRootKind,
    generation: u64,
    digest: [u8; 32],
) -> ObjectKey {
    volume_keys_wire::semantic(id.as_bytes(), kind as u8, generation, &digest, |name| ObjectKey::from_name(name))
}

fn volume_chunk_key(
    id: DatasetId,
    chunk_index: u64,
    generation: u64,
    part: u16,
    digest: [u8; 32],
) -> ObjectKey {
    volume_keys_wire::chunk(id.as_bytes(), chunk_index, generation, part, &digest, |name| ObjectKey::from_name(name))
}

fn filesystem_reclaim_index_key(id: DatasetId, digest: &[u8; 32]) -> ObjectKey {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"tidefs:fs-reclaim-index:v1\0");
    hasher.update(id.as_bytes());
    hasher.update(digest);
    ObjectKey::from_bytes32(*hasher.finalize().as_bytes())
}

fn append_reclaim_update<'a>(
    next: &mut CanonicalPoolRoot,
    update: FilesystemReclaimQueueUpdate<'a>,
    entries: &mut Vec<(ObjectKey, &'a [u8])>,
) -> Result<()> {
    next.catalog.checked()?.validate_kind(update.dataset_id, DatasetRootKind::Filesystem)?;
    let digest = *blake3::hash(update.index).as_bytes();
    next.filesystem_reclaim_indexes.insert(update.dataset_id, digest);
    entries.extend(update.pages.iter().map(|(key, bytes)| (*key, bytes.as_slice())));
    entries.push((filesystem_reclaim_index_key(update.dataset_id, &digest), update.index));
    Ok(())
}

fn volume_map_node_key(id: DatasetId, level: u8, digest: [u8; 32]) -> ObjectKey {
    volume_keys_wire::node(id.as_bytes(), level, &digest, |name| ObjectKey::from_name(name))
}

fn volume_reclaim_plan_key(
    released_reference: DatasetRootRef,
    pool_generation: u64,
    digest: [u8; 32],
) -> ObjectKey {
    let mut bytes = Vec::with_capacity(112);
    bytes.extend_from_slice(b"tidefs:volume-reclaim-plan:v1\0");
    bytes.extend_from_slice(released_reference.dataset_id.as_bytes());
    bytes.push(released_reference.kind as u8);
    bytes.extend_from_slice(&released_reference.semantic_generation.to_le_bytes());
    bytes.extend_from_slice(&pool_generation.to_le_bytes());
    bytes.extend_from_slice(&digest);
    ObjectKey::from_name(bytes)
}

fn load_immutable_object(pool: &Pool, reference: DatasetRootRef) -> Result<Vec<u8>> {
    load_immutable_ref(
        pool,
        ImmutableObjectRef {
            object_key: reference.object_key,
            digest: reference.digest,
        },
    )
}

fn load_immutable_ref(pool: &Pool, reference: ImmutableObjectRef) -> Result<Vec<u8>> {
    let (bytes, digest) = pool
        .get_with_payload_digest(DeviceIoClass::Data, reference.object_key)?
        .ok_or(PoolRuntimeError::CorruptRoot(
            "referenced immutable object is missing",
        ))?;
    if digest != reference.digest {
        return Err(PoolRuntimeError::CorruptRoot(
            "referenced immutable-object digest differs",
        ));
    }
    Ok(bytes)
}

fn volume_leaf_spans(pool: &Pool, leaf: ImmutableObjectRef) -> Result<Vec<volume_ranges::Span>> {
    volume_ranges::decode(&load_immutable_ref(pool, leaf)?)
}

fn decode_fresh_volume_leaf(bytes: Option<Vec<u8>>) -> Result<volume_ranges::DirtyLeaf> {
    Ok(volume_ranges::DirtyLeaf {
        base: bytes.as_deref().map(volume_ranges::decode).transpose()?.unwrap_or_default(),
        ..Default::default()
    })
}

fn prepare_volume_leaf(
    id: DatasetId,
    spans: &[volume_ranges::Span],
    objects: &mut Vec<(ObjectKey, Vec<u8>)>,
) -> Option<ImmutableObjectRef> {
    if spans.is_empty() {
        return None;
    }
    let bytes = volume_ranges::encode(spans);
    let digest = *blake3::hash(&bytes).as_bytes();
    let object_key = volume_keys_wire::leaf(id.as_bytes(), &digest, |name| ObjectKey::from_name(name));
    objects.push((object_key, bytes));
    Some(ImmutableObjectRef { object_key, digest })
}

fn append_volume_dependencies(pool: &mut Pool, objects: &[(ObjectKey, Vec<u8>)]) -> Result<()> {
    for (key, bytes) in objects {
        pool.put(DeviceIoClass::Data, *key, bytes)?;
    }
    Ok(())
}

fn load_volume_span(pool: &Pool, span: volume_ranges::Span) -> Result<Vec<u8>> {
    if let Some(page) = span.pack_page {
        #[cfg(target_os = "linux")]
        return Ok(pool.read_named_pack_allocation(
            span.reference.object_key, page, span.object_blocks, span.reference.digest,
        )?);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = page;
            return Err(PoolRuntimeError::InvalidVolume("selected pack requires Linux"));
        }
    }
    check_volume_span_length(span, load_immutable_ref(pool, span.reference)?)
}

fn check_volume_span_length(span: volume_ranges::Span, bytes: Vec<u8>) -> Result<Vec<u8>> {
    if bytes.len() != usize::from(span.object_blocks) * volume_ranges::BLOCK {
        return Err(PoolRuntimeError::InvalidVolume(
            "volume span payload has the wrong length",
        ));
    }
    Ok(bytes)
}

// Read only overlapping immutable allocations. A retained slice still
// authenticates the whole allocation it names; holes leave zeroed output.
fn read_volume_spans(
    pool: &Pool,
    spans: &[volume_ranges::Span],
    within: usize,
    output: &mut [u8],
) -> Result<()> {
    copy_volume_spans(spans, within, output, |span| load_volume_span(pool, span))
}

fn copy_volume_spans(
    spans: &[volume_ranges::Span],
    within: usize,
    output: &mut [u8],
    load: impl FnMut(volume_ranges::Span) -> Result<Vec<u8>>,
) -> Result<()> {
    let spans = overlapping_volume_spans(spans, within, within + output.len());
    copy_selected_spans(spans.iter().copied(), within, output, load)
}

fn copy_selected_spans(
    spans: impl Iterator<Item = volume_ranges::Span> + Clone,
    within: usize, output: &mut [u8],
    mut load: impl FnMut(volume_ranges::Span) -> Result<Vec<u8>>,
) -> Result<()> {
    if output.is_empty() { return Ok(()); }
    let end = within + output.len();
    let block = volume_ranges::BLOCK;
    let mut reference = None;
    let mut payload = Vec::new();
    let mut copy = |span: volume_ranges::Span| -> Result<()> {
        // Group the reads only: each slice still targets its original offset.
        // At most one authenticated payload is kept, and never across requests.
        let binding = (span.reference, span.pack_page);
        if reference != Some(binding) {
            drop(std::mem::take(&mut payload));
            payload = load(span)?;
            reference = Some(binding);
        }
        if payload.len() != usize::from(span.object_blocks) * block {
            return Err(PoolRuntimeError::InvalidVolume(
                "inconsistent span payload length",
            ));
        }
        let origin = usize::from(span.start) * block;
        let start = within.max(origin);
        let stop = end.min(usize::from(span.end()) * block);
        let source = usize::from(span.offset) * block + start - origin;
        output[start - within..stop - within]
            .copy_from_slice(&payload[source..source + stop - start]);
        Ok(())
    };
    // Coalesce only identical verified allocations. A dirty interval may
    // split a single source into more than one live slice.
    if spans.clone().nth(2).is_none() {
        for span in spans { copy(span)?; }
    } else {
        let mut grouped: Vec<_> = spans.collect();
        grouped.sort_unstable_by_key(|span| (span.reference.object_key, span.pack_page, span.reference.digest));
        for span in grouped { copy(span)?; }
    }
    Ok(())
}

fn collect_volume_root_object_keys(
    pool: &Pool,
    root: &VolumeRoot,
    keys: &mut Vec<ObjectKey>,
) -> Result<()> {
    visit_volume_root_object_keys(pool, root, &mut |key| keys.push(key))
}

// Authenticate the map's entry point before retaining or reusing it. Leave
// the full walk to scrub.
fn verify_volume_map_root(pool: &Pool, root: &VolumeRoot) -> Result<()> {
    if let Some(reference) = root.map_root {
        load_volume_map_node(pool, reference, root.geometry.map_level())?;
    }
    Ok(())
}

fn visit_volume_root_object_keys(
    pool: &Pool,
    root: &VolumeRoot,
    visit: &mut impl FnMut(ObjectKey),
) -> Result<()> {
    let Some(reference) = root.map_root else {
        return Ok(());
    };
    visit_volume_map_object_keys(pool, reference, root.geometry.map_level(), visit, &mut |span| {
        load_volume_span(pool, span)?;
        Ok(())
    })
}

fn distinct_volume_payloads(spans: Vec<volume_ranges::Span>) -> impl Iterator<Item = volume_ranges::Span> {
    let mut verified = BTreeSet::new();
    spans.into_iter().filter(move |span| verified.insert((
        span.reference.object_key, span.reference.digest, span.pack_page, span.object_blocks,
    )))
}

fn visit_volume_map_object_keys(
    pool: &Pool,
    reference: ImmutableObjectRef,
    expected_level: u8,
    visit: &mut impl FnMut(ObjectKey),
    verify_span: &mut impl FnMut(volume_ranges::Span) -> Result<()>,
) -> Result<()> {
    visit(reference.object_key);
    let node = load_volume_map_node(pool, reference, expected_level)?;
    for &child in node.children.values() {
        if expected_level == 0 {
            visit(child.object_key);
            for span in distinct_volume_payloads(volume_leaf_spans(pool, child)?) {
                verify_span(span)?;
                if span.pack_page.is_none() {
                    visit(span.reference.object_key);
                }
            }
        } else {
            visit_volume_map_object_keys(pool, child, expected_level - 1, visit, verify_span)?;
        }
    }
    Ok(())
}

fn visit_canonical_semantic_roots(
    pool: &Pool,
    root: &CanonicalPoolRoot,
    mut visit: impl FnMut(DatasetRootRef) -> Result<()>,
) -> Result<()> {
    for reference in root.dataset_roots.values() {
        visit(reference)?;
        if reference.kind == DatasetRootKind::Snapshot {
            let snapshot = decode_snapshot_root(&load_immutable_object(pool, reference)?)?;
            if snapshot.snapshot_generation != reference.semantic_generation {
                return Err(PoolRuntimeError::InvalidSnapshot(
                    "snapshot generation differs from its typed reference",
                ));
            }
            visit(snapshot.source_reference)?;
        }
    }
    Ok(())
}

fn canonical_root_object_keys_for(pool: &Pool, root: &CanonicalPoolRoot) -> Result<Vec<ObjectKey>> {
    let mut keys = Vec::with_capacity(
        root.dataset_roots
            .len()
            .saturating_add(root.volume_reclaim_cursors.len())
            .saturating_add(1),
    );
    keys.push(canonical_pool_root_key());
    keys.extend(root.filesystem_reclaim_indexes.iter().map(|(&id, digest)| {
        filesystem_reclaim_index_key(id, digest)
    }));
    keys.extend(
        root.volume_reclaim_cursors
            .iter()
            .map(|cursor| cursor.plan.object_key),
    );
    visit_canonical_semantic_roots(pool, root, |reference| {
        keys.push(reference.object_key);
        if reference.kind == DatasetRootKind::Volume {
            let volume = decode_volume_root(&load_immutable_object(pool, reference)?)?;
            collect_volume_root_object_keys(pool, &volume, &mut keys)?;
        }
        Ok(())
    })?;
    replicated_volume::retain(pool, root, &mut keys)?;
    keys.sort_unstable();
    keys.dedup();
    Ok(keys)
}

fn volume_reclaim_candidates(
    pool: &Pool,
    released_reference: DatasetRootRef,
    next: &CanonicalPoolRoot,
) -> Result<Vec<ObjectKey>> {
    let mut released = vec![released_reference.object_key];
    match released_reference.kind {
        DatasetRootKind::Filesystem => {
            return Err(PoolRuntimeError::InvalidVolume(
                "filesystem roots require their own released-root walker",
            ));
        }
        DatasetRootKind::Volume => {
            let volume = decode_volume_root(&load_immutable_object(pool, released_reference)?)?;
            collect_volume_root_object_keys(pool, &volume, &mut released)?;
        }
        DatasetRootKind::Snapshot => {
            let snapshot = decode_snapshot_root(&load_immutable_object(pool, released_reference)?)?;
            if snapshot.source_reference.kind != DatasetRootKind::Volume {
                return Err(PoolRuntimeError::InvalidVolume(
                    "released snapshot is not a volume snapshot",
                ));
            }
            released.push(snapshot.source_reference.object_key);
            let volume =
                decode_volume_root(&load_immutable_object(pool, snapshot.source_reference)?)?;
            collect_volume_root_object_keys(pool, &volume, &mut released)?;
        }
    }
    released.sort_unstable();
    released.dedup();
    let protected: BTreeSet<_> = canonical_root_object_keys_for(pool, next)?
        .into_iter()
        .collect();
    released.retain(|key| !protected.contains(key));
    Ok(released)
}

fn lookup_volume_map(
    pool: &Pool,
    root: Option<ImmutableObjectRef>,
    mut level: u8,
    chunk_index: u64,
) -> Result<Option<ImmutableObjectRef>> {
    let Some(mut reference) = root else {
        return Ok(None);
    };
    loop {
        let digit = ((chunk_index >> (u32::from(level) * 8)) & 0xff) as u8;
        let bytes = load_immutable_ref(pool, reference)?;
        let Some(child) = select_volume_map_child(&bytes, level, digit)? else {
            return Ok(None);
        };
        if level == 0 {
            return Ok(Some(child));
        }
        reference = child;
        level -= 1;
    }
}

// The caller holds the owner. Reuse an authenticated node only along
// the shared prefix, then use the ordinary lookup on each branch.
fn lookup_volume_map_pair(
    pool: &Pool,
    mut root: Option<ImmutableObjectRef>,
    mut level: u8,
    indices: [u64; 2],
) -> Result<[Option<ImmutableObjectRef>; 2]> {
    while let Some(reference) = root {
        let bytes = load_immutable_ref(pool, reference)?;
        let [left, right] = indices.map(|index| volume_map_digit(index, level));
        let node = decode_volume_map_wire_at_level(&bytes, level)?;
        let child = |digit| node.children().find(|(index, _)| *index == digit)
            .map(|(_, row)| volume_map_child_ref(row));
        if level == 0 {
            return Ok([child(left), child(right)]);
        }
        level -= 1;
        if left != right {
            return Ok([
                lookup_volume_map(pool, child(left), level, indices[0])?,
                lookup_volume_map(pool, child(right), level, indices[1])?,
            ]);
        }
        root = child(left);
    }
    Ok([None, None])
}

fn volume_map_digit(index: u64, level: u8) -> u8 {
    ((index >> (u32::from(level) * 8)) & 0xff) as u8
}

// Sorted indices are already partitioned by each ancestor. Keep one
// authenticated node per touched, existing edge, even for shared objects.
fn capture_volume_map_paths(
    pool: &Pool,
    node: &VolumeMapNode,
    indices: &[u64],
    captured: &mut Vec<(ImmutableObjectRef, VolumeMapNode)>,
) -> Result<()> {
    if node.level == 0 {
        return Ok(());
    }
    let digit = |index| volume_map_digit(index, node.level);
    for group in indices.chunk_by(|&a, &b| digit(a) == digit(b)) {
        if let Some(&reference) = node.children.get(&digit(group[0])) {
            let child = load_volume_map_node(pool, reference, node.level - 1)?;
            capture_volume_map_paths(pool, &child, group, captured)?;
            captured.push((reference, child));
        }
    }
    Ok(())
}

enum VolumeMapSource<'a> {
    Guarded(&'a Pool),
    Captured(Vec<(ImmutableObjectRef, VolumeMapNode)>),
}

impl VolumeMapSource<'_> {
    fn load(&mut self, reference: ImmutableObjectRef, level: u8) -> Result<VolumeMapNode> {
        match self {
            Self::Guarded(pool) => load_volume_map_node(pool, reference, level),
            Self::Captured(children) => {
                let index = children.iter().position(|(key, node)| *key == reference && node.level == level)
                    .ok_or(PoolRuntimeError::CorruptRoot("detached volume map is missing a touched child"))?;
                Ok(children.swap_remove(index).1)
            }
        }
    }
}

fn prepare_volume_map(
    source: &mut VolumeMapSource<'_>,
    id: DatasetId,
    current: Option<ImmutableObjectRef>,
    level: u8,
    edits: &[(u64, Option<ImmutableObjectRef>)],
    changed_nodes: &mut Vec<(ObjectKey, Vec<u8>)>,
) -> Result<Option<ImmutableObjectRef>> {
    let node = match current {
        Some(reference) => source.load(reference, level)?,
        None => VolumeMapNode {
            level,
            children: BTreeMap::new(),
        },
    };
    rewrite_volume_map_node(source, id, node, edits, changed_nodes)
}

fn rewrite_volume_map_node(
    source: &mut VolumeMapSource<'_>,
    id: DatasetId,
    mut node: VolumeMapNode,
    edits: &[(u64, Option<ImmutableObjectRef>)],
    changed_nodes: &mut Vec<(ObjectKey, Vec<u8>)>,
) -> Result<Option<ImmutableObjectRef>> {
    let level = node.level;
    let digit = |index| volume_map_digit(index, level);
    for group in edits.chunk_by(|a, b| digit(a.0) == digit(b.0)) {
        let slot = digit(group[0].0);
        let child = if level == 0 {
            group[0].1
        } else {
            prepare_volume_map(
                source,
                id,
                node.children.get(&slot).copied(),
                level - 1,
                group,
                changed_nodes,
            )?
        };
        match child {
            Some(reference) => {
                node.children.insert(slot, reference);
            }
            None => {
                node.children.remove(&slot);
            }
        }
    }
    if node.children.is_empty() {
        return Ok(None);
    }
    let (reference, bytes) = encode_volume_map_ref(id, &node);
    changed_nodes.push((reference.object_key, bytes));
    Ok(Some(reference))
}

/// Growth adds zero digits to old indices. After the shrink admission check,
/// only child zero can exist at each removed level.
fn prepare_volume_map_depth(
    pool: &Pool,
    id: DatasetId,
    root: Option<ImmutableObjectRef>,
    old_level: u8,
    next_level: u8,
    objects: &mut Vec<(ObjectKey, Vec<u8>)>,
) -> Result<Option<ImmutableObjectRef>> {
    let Some(mut reference) = root else {
        return Ok(None);
    };
    for level in ((next_level + 1)..=old_level).rev() {
        let node = load_volume_map_node(pool, reference, level)?;
        let Some(child) = node.children.get(&0).copied() else {
            return Ok(None);
        };
        reference = child;
    }
    for level in (old_level + 1)..=next_level {
        let node = VolumeMapNode {
            level,
            children: BTreeMap::from([(0, reference)]),
        };
        let (parent, bytes) = encode_volume_map_ref(id, &node);
        objects.push((parent.object_key, bytes));
        reference = parent;
    }
    Ok(Some(reference))
}

/// Walk only the rightmost authenticated path. An internal node has at
/// least one child and a leaf at least one ordered, nonempty span. The end
/// of the last span therefore bounds every committed mapping, even if its
/// payload bytes are all zero. No map edits are prepared on refusal.
fn check_volume_shrink_tail(pool: &Pool, root: &VolumeRoot, capacity_bytes: u64) -> Result<()> {
    let Some(mut reference) = root.map_root else {
        return Ok(());
    };
    let mut chunk = 0;
    for level in (0..=root.geometry.map_level()).rev() {
        let node = load_volume_map_node(pool, reference, level)?;
        let (&digit, &child) = node.children.last_key_value().ok_or(
            PoolRuntimeError::InvalidVolume("empty volume-map node"),
        )?;
        chunk = (chunk << 8) | u64::from(digit);
        reference = child;
    }
    let spans = volume_leaf_spans(pool, reference)?;
    let span = spans.last().ok_or(PoolRuntimeError::InvalidVolume("empty volume leaf"))?;
    let last_end = chunk
        .checked_mul(VOLUME_CHUNK_SIZE as u64)
        .and_then(|offset| offset.checked_add(u64::from(span.end()) * volume_ranges::BLOCK as u64))
        .ok_or(PoolRuntimeError::InvalidVolume("volume map exceeds maximum capacity"))?;
    if last_end > root.geometry.capacity_bytes {
        return Err(PoolRuntimeError::InvalidVolume("volume map extends past committed capacity"));
    }
    if last_end > capacity_bytes {
        return Err(PoolRuntimeError::InvalidVolume("shrink would remove mapped tail blocks; discard the tail first"));
    }
    Ok(())
}

fn encode_volume_map_ref(id: DatasetId, node: &VolumeMapNode) -> (ImmutableObjectRef, Vec<u8>) {
    let bytes = encode_volume_map_node(node);
    let digest = *blake3::hash(&bytes).as_bytes();
    (
        ImmutableObjectRef {
            object_key: volume_map_node_key(id, node.level, digest),
            digest,
        },
        bytes,
    )
}

fn load_volume_map_node(
    pool: &Pool,
    reference: ImmutableObjectRef,
    expected_level: u8,
) -> Result<VolumeMapNode> {
    decode_volume_map_at_level(&load_immutable_ref(pool, reference)?, expected_level)
}

fn decode_volume_map_at_level(bytes: &[u8], expected_level: u8) -> Result<VolumeMapNode> {
    let node = decode_volume_map_node(bytes)?;
    if node.level != expected_level {
        return Err(PoolRuntimeError::InvalidVolume(
            "volume map level differs from its parent",
        ));
    }
    Ok(node)
}

fn validate_root_kind(id: DatasetId, kind: DatasetRootKind, actual: DatasetRootKind) -> Result<()> {
    if actual != kind {
        return Err(PoolRuntimeError::WrongRootType {
            dataset_id: id,
            expected: kind,
            actual,
        });
    }
    Ok(())
}

// An immutable projection of the candidate catalog, never an authority on
// its own. Duplicate IDs make the catalog ambiguous even if kinds match.
#[derive(Debug)]
struct CatalogRootJoin(Vec<(DatasetId, DatasetRootKind)>);

impl CatalogRootJoin {
    fn new(catalog: &DatasetCatalog) -> Result<Self> {
        let mut rows = Vec::with_capacity(catalog.len());
        catalog.for_each_identity(|id, ty| rows.push((id, DatasetRootKind::from_dataset_type(ty))));
        rows.sort_unstable_by_key(|row| row.0);
        if rows.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(PoolRuntimeError::CorruptRoot("duplicate dataset identity in catalog"));
        }
        Ok(Self(rows))
    }

    fn kind(&self, id: DatasetId) -> Option<DatasetRootKind> {
        self.0.binary_search_by_key(&id, |row| row.0).ok().map(|pos| self.0[pos].1)
    }

    fn validate_kind(&self, id: DatasetId, kind: DatasetRootKind) -> Result<()> {
        let actual = self.kind(id).ok_or(PoolRuntimeError::CorruptRoot("typed root has no catalog entry"))?;
        validate_root_kind(id, kind, actual)
    }

    fn validate_roots(&self,
        roots: impl Iterator<Item = (DatasetId, DatasetRootRef)>,
    ) -> Result<()> {
        let mut count = 0;
        // Both inputs are ordered by the same full ID. Skip catalog-only
        // rows for now so a malformed typed row keeps its original error.
        let mut rows = self.0.iter();
        for (id, reference) in roots {
            count += 1;
            if id != reference.dataset_id {
                return Err(PoolRuntimeError::CorruptRoot(
                    "dataset-root table key differs from record identity",
                ));
            }
            let (_, actual) = rows.find(|(row, _)| row >= &id).filter(|(row, _)| row == &id)
                .ok_or(PoolRuntimeError::CorruptRoot("typed root has no catalog entry"))?;
            validate_root_kind(id, reference.kind, *actual)?;
        }
        // Both keys are unique and every typed root is bound above, so equal
        // counts exclude a catalog row that lacks a semantic root.
        if self.0.len() != count {
            return Err(PoolRuntimeError::CorruptRoot(
                "catalog entry has no typed semantic root",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
fn validate_catalog_root_types(
    catalog: &DatasetCatalog,
    roots: &BTreeMap<DatasetId, DatasetRootRef>,
) -> Result<()> {
    CatalogRootJoin::new(catalog)?.validate_roots(roots.iter().map(|(id, root)| (*id, *root)))
}

fn encode_volume_reclaim_plan(keys: &[ObjectKey]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + 2 + 4 + keys.len().saturating_mul(32) + CHECKSUM_LEN);
    bytes.extend_from_slice(VOLUME_RECLAIM_PLAN_MAGIC);
    bytes.extend_from_slice(&VOLUME_RECLAIM_PLAN_VERSION.to_le_bytes());
    bytes.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    for key in keys {
        bytes.extend_from_slice(key.as_bytes());
    }
    let digest = blake3::hash(&bytes);
    bytes.extend_from_slice(digest.as_bytes());
    bytes
}

fn load_volume_reclaim_plan(pool: &Pool, reference: ImmutableObjectRef) -> Result<Vec<ObjectKey>> {
    let bytes = load_immutable_ref(pool, reference)?;
    const HEADER: usize = 8 + 2 + 4;
    if bytes.len() < HEADER + CHECKSUM_LEN || &bytes[..8] != VOLUME_RECLAIM_PLAN_MAGIC {
        return Err(PoolRuntimeError::CorruptRoot(
            "bad volume-reclaim plan header",
        ));
    }
    let payload_len = bytes.len() - CHECKSUM_LEN;
    if blake3::hash(&bytes[..payload_len]).as_bytes() != &bytes[payload_len..] {
        return Err(PoolRuntimeError::CorruptRoot(
            "volume-reclaim plan checksum mismatch",
        ));
    }
    let mut offset = 8;
    if take_u16(&bytes, &mut offset)? != VOLUME_RECLAIM_PLAN_VERSION {
        return Err(PoolRuntimeError::CorruptRoot(
            "unsupported volume-reclaim plan version",
        ));
    }
    let count = take_u32(&bytes, &mut offset)? as usize;
    if count > MAX_VOLUME_RECLAIM_PLAN_KEYS
        || offset.checked_add(count.saturating_mul(32)) != Some(payload_len)
    {
        return Err(PoolRuntimeError::CorruptRoot(
            "volume-reclaim plan length fields disagree",
        ));
    }
    let mut keys = Vec::with_capacity(count);
    for _ in 0..count {
        keys.push(ObjectKey::from_bytes32(take_array::<32>(
            &bytes,
            &mut offset,
        )?));
    }
    if keys.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(PoolRuntimeError::CorruptRoot(
            "volume-reclaim plan keys are not strictly ordered",
        ));
    }
    Ok(keys)
}

#[cfg(test)]
std::thread_local! {
    #[cfg(target_os = "linux")]
    static FILE_OBLIGATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    #[cfg(target_os = "linux")]
    static ROOT_CANDIDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FUNDED_ERASURE_VOLUMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static POOL_ROOT_ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn encode_pool_root(root: &CanonicalPoolRoot) -> Vec<u8> {
    let mut bytes = encode_pool_body(root);
    let trailer = blake3::hash(&bytes);
    bytes.extend_from_slice(trailer.as_bytes());
    bytes
}

fn encode_pool_body(root: &CanonicalPoolRoot) -> Vec<u8> {
    #[cfg(test)]
    POOL_ROOT_ENCODINGS.with(|calls| calls.set(calls.get() + 1));
    let catalog = root.catalog.encoded();
    let properties = &root.pool_properties.wire;
    let mut bytes = Vec::with_capacity(root.encoded_len());
    bytes.extend_from_slice(POOL_ROOT_MAGIC);
    let version = if root.filesystem_reclaim_indexes.is_empty() {
        POOL_ROOT_VERSION
    } else {
        POOL_ROOT_VERSION_RECLAIM
    };
    bytes.extend_from_slice(&version.to_le_bytes());
    bytes.extend_from_slice(&root.generation.to_le_bytes());
    bytes.extend_from_slice(&(catalog.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(properties.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(root.dataset_roots.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(root.volume_reclaim_cursors.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(root.member_next_records.len() as u32).to_le_bytes());
    bytes.push(if root.pack_directory.is_some() { 2 } else { u8::from(root.replicated_volume.is_some()) });
    if version == POOL_ROOT_VERSION_RECLAIM {
        bytes.extend_from_slice(&(root.filesystem_reclaim_indexes.len() as u32).to_le_bytes());
    }
    bytes.extend_from_slice(catalog);
    bytes.extend_from_slice(properties);
    root.dataset_roots.append_to(&mut bytes, &root.file_reservations);
    for cursor in root.volume_reclaim_cursors.iter() {
        bytes.extend_from_slice(cursor.plan.object_key.as_bytes());
        bytes.extend_from_slice(&cursor.plan.digest);
        bytes.extend_from_slice(&cursor.candidate_count.to_le_bytes());
        bytes.extend_from_slice(&cursor.next_index.to_le_bytes());
    }
    if let Some(binding) = root.replicated_volume {
        binding.encode(&mut bytes);
    }
    for (guid, next) in &root.member_next_records {
        bytes.extend_from_slice(guid);
        bytes.extend_from_slice(&next.to_le_bytes());
    }
    for (id, digest) in root.filesystem_reclaim_indexes.iter() {
        bytes.extend_from_slice(id.as_bytes());
        bytes.extend_from_slice(digest);
    }
    if let Some(directory) = &root.pack_directory {
        bytes.extend_from_slice(directory.as_os_str().as_encoded_bytes());
    }
    bytes
}

fn volume_pack_path(bytes: &[u8]) -> Result<PathBuf> {
    let path = std::str::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|_| PoolRuntimeError::InvalidVolume("pack directory path must be UTF-8"))?;
    if bytes.len() > 4096 || bytes.contains(&0) || !path.is_absolute()
        || path.components().any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(PoolRuntimeError::InvalidVolume("pack directory path must be absolute and exact"));
    }
    Ok(path)
}

fn decode_pool_root(bytes: &[u8]) -> Result<CanonicalPoolRoot> {
    let wire = pool_root_wire::Root::decode_layout(bytes, true).map_err(PoolRuntimeError::CorruptRoot)?;
    decode_typed_pool_root(wire)
}

fn decode_typed_pool_root(wire: pool_root_wire::Root<'_>) -> Result<CanonicalPoolRoot> {
    let pack_directory = wire.pack_directory.map(volume_pack_path).transpose()?;
    let catalog = DatasetCatalog::decode(wire.catalog)?;
    let pool_properties = PropertySet::from_key_value_blob(wire.properties);
    let (dataset_roots, file_reservations) = selected_rows::RootRows::recover(&wire)?;
    let reclaim_cursor_count = wire.reclaim_cursors.len() / 80;
    if reclaim_cursor_count > MAX_PENDING_VOLUME_RECLAIM_PLANS {
        return Err(PoolRuntimeError::CorruptRoot(
            "too many volume-reclaim cursors",
        ));
    }
    let mut volume_reclaim_cursors = Vec::with_capacity(reclaim_cursor_count);
    let mut reclaim_plan_keys = BTreeSet::new();
    let mut offset = 0;
    for _ in 0..reclaim_cursor_count {
        let plan = ImmutableObjectRef {
            object_key: ObjectKey::from_bytes32(take_array::<32>(
                wire.reclaim_cursors,
                &mut offset,
            )?),
            digest: take_array::<32>(wire.reclaim_cursors, &mut offset)?,
        };
        let candidate_count = take_u64(wire.reclaim_cursors, &mut offset)?;
        let next_index = take_u64(wire.reclaim_cursors, &mut offset)?;
        if candidate_count == 0
            || candidate_count > MAX_VOLUME_RECLAIM_PLAN_KEYS as u64
            || next_index > candidate_count
            || !reclaim_plan_keys.insert(plan.object_key)
        {
            return Err(PoolRuntimeError::CorruptRoot(
                "invalid volume-reclaim cursor",
            ));
        }
        volume_reclaim_cursors.push(VolumeReclaimCursor {
            plan,
            candidate_count,
            next_index,
        });
    }
    let replicated_volume = wire
        .replica
        .map(|bytes| replicated_volume::Binding::decode(bytes, &mut 0))
        .transpose()?;
    let mut member_next_records = BTreeMap::new();
    for member in wire.member_frontiers.chunks_exact(24) {
        let guid = member[..16].try_into().unwrap();
        let next = u64::from_le_bytes(member[16..].try_into().unwrap());
        if next == 0 || member_next_records.insert(guid, next).is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "invalid member record frontier",
            ));
        }
    }
    let mut filesystem_reclaim_indexes = BTreeMap::new();
    for row in wire.reclaim_indexes.chunks_exact(48) {
        let id = DatasetId::from_bytes(row[..16].try_into().unwrap());
        let digest = row[16..].try_into().unwrap();
        if filesystem_reclaim_indexes.insert(id, digest).is_some() {
            return Err(PoolRuntimeError::CorruptRoot(
                "duplicate filesystem reclaim index",
            ));
        }
    }
    let root = CanonicalPoolRoot {
        generation: wire.generation,
        encoded_selection: None,
        checked_predecessor: None,
        catalog: RootCatalog::new(catalog),
        pool_properties: RootProperties::new(pool_properties),
        dataset_roots,
        filesystem_reclaim_indexes: filesystem_reclaim_indexes.into(),
        file_reservations,
        volume_reclaim_cursors: Arc::new(volume_reclaim_cursors),
        pack_directory,
        replicated_volume,
        member_next_records,
    };
    root.validate_bindings(None)?;
    Ok(root)
}

fn encode_volume_root(root: &VolumeRoot) -> Vec<u8> {
    volume_root_wire::Volume {
        generation: root.generation,
        capacity: root.geometry.capacity_bytes,
        block: root.geometry.block_size_bytes,
        logical: root.geometry.logical_sector_size,
        physical: root.geometry.physical_sector_size,
        optimal: root.geometry.optimal_io_size,
        discard: root.geometry.discard_granularity_bytes,
        resize_generation: root.resize_generation,
        snapshot_generation: root.snapshot_generation,
        map: root.map_root.map(|r| (*r.object_key.as_bytes(), r.digest)),
    }
    .encode()
    .to_vec()
}

fn decode_volume_root(bytes: &[u8]) -> Result<VolumeRoot> {
    let wire = volume_root_wire::Volume::decode(bytes).map_err(PoolRuntimeError::InvalidVolume)?;
    Ok(VolumeRoot {
        geometry: VolumeGeometry {
            capacity_bytes: wire.capacity,
            block_size_bytes: wire.block,
            logical_sector_size: wire.logical,
            physical_sector_size: wire.physical,
            optimal_io_size: wire.optimal,
            discard_granularity_bytes: wire.discard,
        },
        generation: wire.generation,
        resize_generation: wire.resize_generation,
        snapshot_generation: wire.snapshot_generation,
        map_root: wire.map.map(|(key, digest)| ImmutableObjectRef {
            object_key: ObjectKey::from_bytes32(key),
            digest,
        }),
    })
}

fn encode_snapshot_root(root: &SnapshotRoot) -> Vec<u8> {
    let source = root.source_reference;
    snapshot_root_wire::Snapshot {
        generation: root.snapshot_generation,
        source_id: *source.dataset_id.as_bytes(),
        source_kind: source.kind as u8,
        source_generation: source.semantic_generation,
        source_key: *source.object_key.as_bytes(),
        source_digest: source.digest,
    }
    .encode()
    .to_vec()
}

fn decode_snapshot_root(bytes: &[u8]) -> Result<SnapshotRoot> {
    let wire = snapshot_root_wire::Snapshot::decode(bytes)
        .map_err(PoolRuntimeError::InvalidSnapshot)?;
    SnapshotRoot::new(
        wire.generation,
        DatasetRootRef {
            dataset_id: DatasetId::from_bytes(wire.source_id),
            kind: DatasetRootKind::decode(wire.source_kind)?,
            object_key: ObjectKey::from_bytes32(wire.source_key),
            digest: wire.source_digest,
            semantic_generation: wire.source_generation,
        },
    )
}

fn volume_map_encoded_len(children: u64) -> u64 {
    volume_map_wire::map_len(children)
}

fn encode_volume_map_node(node: &VolumeMapNode) -> Vec<u8> {
    let mut bytes = vec![0; volume_map_encoded_len(node.children.len() as u64) as usize];
    let children = node.children.iter().map(|(&digit, reference)| {
        (digit, volume_map_wire::Reference {
            key: *reference.object_key.as_bytes(),
            digest: reference.digest,
        })
    });
    volume_map_wire::encode_node(&mut bytes, node.level, children).expect("valid volume map node");
    bytes
}

fn decode_volume_map_node(bytes: &[u8]) -> Result<VolumeMapNode> {
    let node = volume_map_wire::Node::decode(bytes).map_err(PoolRuntimeError::InvalidVolume)?;
    let children = node
        .children()
        .map(|(index, row)| (index, volume_map_child_ref(row)))
        .collect();
    Ok(VolumeMapNode {
        level: node.level,
        children,
    })
}

fn select_volume_map_child(
    bytes: &[u8],
    expected_level: u8,
    digit: u8,
) -> Result<Option<ImmutableObjectRef>> {
    let node = decode_volume_map_wire_at_level(bytes, expected_level)?;
    let selected = node
        .children()
        .find(|(index, _)| *index == digit)
        .map(|(_, row)| volume_map_child_ref(row));
    Ok(selected)
}

fn decode_volume_map_wire_at_level(bytes: &[u8], expected_level: u8) -> Result<volume_map_wire::Node<'_>> {
    let node = volume_map_wire::Node::decode(bytes).map_err(PoolRuntimeError::InvalidVolume)?;
    if node.level != expected_level {
        return Err(PoolRuntimeError::InvalidVolume("volume map level differs from its parent"));
    }
    Ok(node)
}

fn volume_map_child_ref(row: volume_map_wire::Reference) -> ImmutableObjectRef {
    ImmutableObjectRef {
        object_key: ObjectKey::from_bytes32(row.key),
        digest: row.digest,
    }
}

fn take_u16(bytes: &[u8], offset: &mut usize) -> Result<u16> {
    Ok(u16::from_le_bytes(take_array(bytes, offset)?))
}

fn take_u32(bytes: &[u8], offset: &mut usize) -> Result<u32> {
    Ok(u32::from_le_bytes(take_array(bytes, offset)?))
}

fn take_u64(bytes: &[u8], offset: &mut usize) -> Result<u64> {
    Ok(u64::from_le_bytes(take_array(bytes, offset)?))
}

fn take_array<const N: usize>(bytes: &[u8], offset: &mut usize) -> Result<[u8; N]> {
    let end = offset
        .checked_add(N)
        .ok_or(PoolRuntimeError::CorruptRoot("decode length overflow"))?;
    let value = bytes
        .get(*offset..end)
        .ok_or(PoolRuntimeError::CorruptRoot("truncated encoding"))?
        .try_into()
        .map_err(|_| PoolRuntimeError::CorruptRoot("truncated encoding"))?;
    *offset = end;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;

    pub(super) fn runtime(path: &Path) -> PoolRuntime {
        let device = path.join("device.img");
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&device)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        PoolRuntime::open_block_devices(
            path,
            &[device],
            "tank",
            PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        )
        .unwrap()
    }

    pub(super) fn create_volume(runtime: &mut PoolRuntime, name: &str, byte: u8) -> DatasetId {
        let id = DatasetId::from_bytes([byte; 16]);
        runtime
            .create_volume(
                name,
                id,
                4 * 1024 * 1024,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        id
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires the Store distributed-repair feature; optionally run on six disposable loop members"]
    fn cold_erasure_composition_refuses_absent_targets_despite_readable_roots() {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};

        let dir = tempfile::tempdir().unwrap();
        let devices: Vec<_> = if let Some(paths) = std::env::var_os("TIDEFS_TEST_COLD_EC_MEMBERS") {
            let paths: Vec<_> = std::env::split_paths(&paths).collect();
            assert_eq!(paths.len(), 6);
            let mut ids = std::collections::BTreeSet::new();
            for path in &paths {
                let meta = path.metadata().unwrap();
                assert!(meta.file_type().is_block_device() && ids.insert(meta.rdev()));
            }
            paths
        } else {
            (0..6).map(|i| {
                let path = dir.path().join(format!("member-{i}.img"));
                std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
                path
            }).collect()
        };
        let options = StoreOptions::default();
        let policy = PoolRedundancyPolicy::erasure(4, 2);
        let properties = PoolProperties { redundancy_policy: policy, ..PoolProperties::default() };
        let mut writer = PoolRuntime::open_block_devices(dir.path(), &devices, "cold-ec", policy, &options).unwrap();
        let id = create_volume(&mut writer, "vol", 42);
        let mut volume = writer.open_volume("vol").unwrap();
        let payload: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        volume.write_blocks(&writer, 0, &payload).unwrap();
        volume.flush(&mut writer).unwrap();
        drop(volume);
        let snapshot = writer.create_volume_snapshot("vol@keep").unwrap();
        writer.finish_local_carrier_sync().unwrap();
        let selected = writer.dataset_root(id).unwrap();
        let canonical = Pool::canonical_root_key();
        let keys = [canonical, selected.object_key];
        let exact = keys.map(|key| writer.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap());
        assert_eq!(blake3::hash(&exact[1].0).as_bytes(), &selected.digest);
        for (_, receipt) in &exact {
            assert_eq!(receipt.targets.len(), 6);
            assert_eq!(receipt.policy, policy);
        }
        let generation = writer.generation();
        let frontier = writer.pool().raw_member_next_records();
        let config = writer.pool().config().clone();
        drop(writer);

        let reopen_full = || {
            let owner = PoolRuntime::open_block_devices_read_only(dir.path(), &devices, "cold-ec", policy, &options).unwrap();
            assert_eq!(owner.generation(), generation);
            assert_eq!(owner.dataset_root(id), Some(selected));
            assert_eq!(owner.list_volume_snapshots().unwrap(), vec![snapshot.clone()]);
            assert_eq!(owner.open_volume("vol").unwrap().read_blocks(&owner, 0, 1).unwrap(), payload);
            assert_eq!(owner.pool().raw_member_next_records(), frontier);
        };
        eprintln!("EC_COLD_INSPECTION begin");
        reopen_full();
        for (case, missing, readable) in [
            ("one-member", &[2][..], true), ("one-rack", &[0, 1][..], true),
            ("shared-feed", &[1, 3, 5][..], false),
        ] {
            let mut surviving = config.clone();
            surviving.devices = config.devices.iter().enumerate()
                .filter(|(index, _)| !missing.contains(index)).map(|(_, device)| device.clone()).collect();
            eprintln!("EC_COLD_CASE begin case={case}");
            let pool = Pool::open_read_only_existing(surviving, properties.clone(), &options).unwrap();
            assert!(pool.is_read_only());
            let absent_guids: Vec<_> = exact[0].1.targets.iter()
                .filter(|target| missing.contains(&(target.device_index as usize)))
                .map(|target| target.device_guid).collect();
            assert_eq!(absent_guids.len(), missing.len());
            let survivor_frontier: BTreeMap<_, _> = frontier.iter()
                .filter(|(guid, _)| !absent_guids.contains(guid)).map(|(guid, next)| (*guid, *next)).collect();
            assert_eq!(pool.raw_member_next_records(), survivor_frontier);
            for (key, (body, receipt)) in keys.into_iter().zip(&exact) {
                assert_eq!(pool.placement_receipt_for_key(DeviceIoClass::Data, key).unwrap().as_ref(), Some(receipt));
                assert_eq!(pool.get_requiring_placement_receipt(DeviceIoClass::Data, key).unwrap().as_deref(),
                    readable.then_some(body.as_slice()));
            }
            assert!(matches!(PoolRuntime::open(pool), Err(PoolRuntimeError::Store(StoreError::InvalidOptions {
                reason: "strict read could not resolve every receipt target",
            }))));
            eprintln!("EC_COLD_CASE end case={case} survivors={} ordinary_exact={readable} composition=refused", 6 - missing.len());
        }
        reopen_full();
        eprintln!("EC_COLD_INSPECTION end");
    }

    #[test]
    fn failed_clean_flush_closes_buffered_volume_admission() {
        use std::io::{Read, Seek, SeekFrom, Write};

        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("device.img");
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 1);
        let mut volume = owner.open_volume("vol").unwrap();

        let mut image = OpenOptions::new().read(true).write(true).open(device).unwrap();
        let mut bytes = Vec::new();
        image.read_to_end(&mut bytes).unwrap();
        let marker = bytes
            .windows(8)
            .rposition(|window| window == b"TFSPGH1\0")
            .expect("raw Pool has a receipt-generation marker");
        let checksum_tail = marker + 63;
        image.seek(SeekFrom::Start(checksum_tail as u64)).unwrap();
        image.write_all(&[bytes[checksum_tail] ^ 0x5a]).unwrap();
        image.sync_all().unwrap();

        assert!(matches!(volume.flush(&mut owner), Err(PoolRuntimeError::Store(_))));
        assert!(owner.publication_requires_reopen());
        assert!(matches!(
            volume.write_blocks(&owner, 0, &vec![0x44; 4096]),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
    }

    #[test]
    fn fragmented_volume_read_loads_each_exact_reference_once_and_preserves_holes() {
        use volume_ranges::{BLOCK, Span};
        let object_key = ObjectKey::from_bytes32([1; 32]);
        let a = ImmutableObjectRef {
            object_key,
            digest: [1; 32],
        };
        let b = ImmutableObjectRef {
            object_key,
            digest: [2; 32],
        };
        let outside = ImmutableObjectRef {
            object_key,
            digest: [3; 32],
        };
        let span = |start, offset, reference| Span {
            start,
            count: 1,
            offset,
            object_blocks: 3,
            pack_page: None,
            reference,
        };
        let spans = [
            span(0, 0, outside),
            span(1, 0, a),
            span(2, 0, b),
            span(4, 2, a),
            span(5, 1, b),
            span(6, 2, outside),
        ];
        let mut output = vec![0; 5 * BLOCK];
        let mut loaded = Vec::new();
        copy_volume_spans(&spans, BLOCK, &mut output, |span| {
            assert_ne!(span.reference, outside);
            loaded.push(span.reference);
            let base = if span.reference == a { 10 } else { 20 };
            Ok((0..3)
                .flat_map(|i| std::iter::repeat_n(base + i, BLOCK))
                .collect())
        })
        .unwrap();
        assert_eq!(loaded, [a, b]);
        for (page, byte) in output.chunks_exact(BLOCK).zip([10, 20, 0, 12, 21]) {
            assert!(page.iter().all(|&b| b == byte));
        }
        let mut inconsistent = spans;
        inconsistent[3].object_blocks = 4;
        assert!(matches!(
            copy_volume_spans(&inconsistent, BLOCK, &mut output, |_| Ok(vec![
                0;
                3 * BLOCK
            ])),
            Err(PoolRuntimeError::InvalidVolume(
                "inconsistent span payload length"
            ))
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires the Store distributed-repair feature"]
    fn funded_erasure_volume_reopens_at_the_last_flush() {
        let dir = tempfile::tempdir().unwrap();
        let devices: Vec<_> = (0..3).map(|i| {
            let path = dir.path().join(format!("member-{i}.img"));
            std::fs::File::create(&path).unwrap().set_len(64 << 20).unwrap();
            path
        }).collect();
        let policy = PoolRedundancyPolicy::erasure(2, 1);
        let options = StoreOptions::default();
        let mut writer = PoolRuntime::open_block_devices(dir.path(), &devices, "funded-ec", policy, &options).unwrap();
        let id = create_volume(&mut writer, "vol", 42);
        let mut volume = writer.open_volume("vol").unwrap();
        let before = writer.generation();
        let attempts = FUNDED_ERASURE_VOLUMES.get();
        for byte in [0x21, 0x42] {
            volume.write_blocks(&writer, 0, &[byte; 4096]).unwrap();
            volume.flush(&mut writer).unwrap();
        }
        assert_eq!(FUNDED_ERASURE_VOLUMES.get() - attempts, 2);
        assert_eq!(writer.generation(), before + 2);
        let selected = writer.dataset_root(id).unwrap();
        volume.write_blocks(&writer, 0, &[0x63; 4096]).unwrap();
        drop(volume);
        drop(writer);
        let reader = PoolRuntime::open_block_devices_read_only(dir.path(), &devices, "funded-ec", policy, &options).unwrap();
        assert_eq!(reader.generation(), before + 2);
        assert_eq!(reader.dataset_root(id), Some(selected));
        assert_eq!(reader.open_volume("vol").unwrap().read_blocks(&reader, 0, 1).unwrap(), [0x42; 4096]);
    }

    #[test]
    fn raw_volume_overwrite_encodes_pool_root_once_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 73);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x21; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        volume.write_blocks(&owner, 0, &[0x42; 4096]).unwrap();
        let before = POOL_ROOT_ENCODINGS.get();
        let quoted_len = owner.canonical_root_len;
        volume.flush(&mut owner).unwrap();
        assert_eq!(POOL_ROOT_ENCODINGS.get() - before, 1);
        assert_eq!(owner.canonical_root_len, quoted_len);
        let owner = reopen(owner);
        assert_eq!(owner.canonical_root_len, quoted_len);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x42; 4096]);
        assert_eq!(volume.read_blocks(&owner, 1, 1).unwrap(), [0; 4096]);
    }

    #[test]
    fn local_volume_flush_prepares_one_shared_map_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 73);
        let mut volume = owner.open_volume("vol").unwrap();
        let second = (VOLUME_CHUNK_SIZE / 4096) as u64;
        let guard = 2 * second;
        for (block, byte) in [(0, 0x11), (second, 0x22), (guard, 0x33), (3 * second, 0x44)] {
            volume.write_blocks(&owner, block, &[byte; 4096]).unwrap();
        }
        volume.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("vol@old").unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        let before = *owner
            .pool
            .raw_member_next_records()
            .values()
            .next()
            .unwrap();
        volume.write_blocks(&owner, 0, &[0x41; 4096]).unwrap();
        volume.write_blocks(&owner, second, &[0x52; 4096]).unwrap();
        volume.zero_blocks(&owner, 3 * second, second).unwrap();
        volume.flush(&mut owner).unwrap();
        let after = *owner
            .pool
            .raw_member_next_records()
            .values()
            .next()
            .unwrap();
        // Two payloads, two sparse descriptors, eight common radix nodes,
        // and the usual semantic/canonical publication (including receipts).
        assert!(after - before <= 31, "{} appended records", after - before);
        let owner = reopen(owner);
        let live = owner.open_volume("vol").unwrap();
        let (_, receipt, snapshot) = owner.open_volume_snapshot("vol@old").unwrap();
        let (_, held) = owner
            .validate_volume_snapshot("vol@old", receipt, &snapshot)
            .unwrap();
        for (block, live_byte, held_byte) in [
            (0, 0x41, 0x11),
            (second, 0x52, 0x22),
            (guard, 0x33, 0x33),
            (3 * second, 0, 0x44),
        ] {
            assert_eq!(
                live.read_blocks(&owner, block, 1).unwrap(),
                [live_byte; 4096]
            );
            let leaf = lookup_volume_map(
                &owner.pool,
                held.map_root,
                held.geometry.map_level(),
                block / second,
            )
            .unwrap()
            .unwrap();
            let spans = volume_leaf_spans(&owner.pool, leaf).unwrap();
            let mut bytes = vec![0; 4096];
            read_volume_spans(&owner.pool, &spans, 0, &mut bytes).unwrap();
            assert_eq!(bytes, [held_byte; 4096]);
        }
    }

    #[test]
    fn volume_root_refuses_superseded_development_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 76);
        let volume = owner.open_volume("vol").unwrap();
        let mut retired = encode_volume_root(&volume.root);
        retired.truncate(VOLUME_ROOT_PAYLOAD_LEN);
        retired.drain(VOLUME_ROOT_PAYLOAD_LEN - 67..VOLUME_ROOT_PAYLOAD_LEN - 65);
        retired.extend_from_slice(blake3::hash(&retired).as_bytes());
        assert!(matches!(
            decode_volume_root(&retired),
            Err(PoolRuntimeError::InvalidVolume("bad volume-root header"))
        ));
    }

    #[test]
    fn bounded_payload_parts_keep_exact_offsets_and_charge_each_object() {
        use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 78);
        let mut volume = owner.open_volume("vol").unwrap();
        // Two identical full payloads must have different placement keys.
        // A hole between them must not shift the stored block offsets.
        let part = (1..=PAYLOAD_BLOCKS)
            .flat_map(|i| std::iter::repeat_n(i as u8, BLOCK))
            .collect::<Vec<_>>();
        volume.write_blocks(&owner, 0, &part).unwrap();
        volume
            .write_blocks(&owner, PAYLOAD_BLOCKS as u64 + 1, &part)
            .unwrap();
        volume
            .write_blocks(&owner, 2 * PAYLOAD_BLOCKS as u64 + 1, &[0x79; BLOCK])
            .unwrap();
        let mut dependencies = Vec::new();
        volume
            .prepare_volume_write(&owner, 2, &mut dependencies)
            .unwrap();
        assert_eq!(dependencies[0].1, part);
        assert_eq!(dependencies[1].1, part);
        assert_ne!(dependencies[0].0, dependencies[1].0);
        assert_eq!(dependencies[2].1, [0x79; BLOCK]);
        let leaf_and_payload_cost = dependencies[..4]
            .iter()
            .map(|(_, bytes)| {
                owner
                    .pool
                    .data_object_append_cost(bytes.len() as u64)
                    .unwrap()
            })
            .sum::<u64>();
        assert!(volume.range_append_bytes >= leaf_and_payload_cost);

        volume.flush(&mut owner).unwrap();
        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        let leaf = lookup_volume_map(
            &owner.pool,
            volume.root.map_root,
            volume.root.geometry.map_level(),
            0,
        )
        .unwrap()
        .unwrap();
        let spans = volume_leaf_spans(&owner.pool, leaf).unwrap();
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[1].start as usize, PAYLOAD_BLOCKS + 1);
        assert_eq!(spans[1].offset, 0);
        assert_eq!(
            volume
                .read_blocks(&owner, 0, 2 * PAYLOAD_BLOCKS as u64 + 2)
                .unwrap(),
            [part.as_slice(), &[0; BLOCK], part.as_slice(), &[0x79; BLOCK]].concat(),
        );
    }

    #[test]
    fn bound_snapshot_refuses_before_split_dependency_writes() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 78);
        let before = owner.dataset_root(id).unwrap();
        owner
            .bind_replicated_volume("vol", *id.as_bytes(), before.digest, [42; 32])
            .unwrap();
        // Force the split publication path with a live external deadline.
        owner
            .install_external_mutation_deadline(ExternalMutationDeadline::new_until(
                Instant::now() + Duration::from_secs(60),
            ))
            .unwrap();
        assert!(!owner.can_protect_coupled_raw_root());
        let generation = owner.generation();
        let media = dir.path().join("device.img");
        let disk_before = blake3::hash(&std::fs::read(&media).unwrap());
        assert!(matches!(
            owner.create_volume_snapshot("vol@localonly"),
            Err(PoolRuntimeError::InvalidVolume(
                "replicated volume requires the voter quorum"
            ))
        ));
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.dataset_root(id), Some(before));
        assert!(owner.list_volume_snapshots().unwrap().is_empty());
        assert_eq!(
            blake3::hash(&std::fs::read(&media).unwrap()),
            disk_before,
            "refused snapshot wrote dependencies before checking quorum authority"
        );
    }

    #[test]
    fn bound_volume_keeps_one_legacy_payload_per_leaf() {
        use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 79);
        let seed = owner.dataset_root(id).unwrap().digest;
        owner
            .bind_replicated_volume("vol", *id.as_bytes(), seed, [42; 32])
            .unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        let data = vec![0x71; (PAYLOAD_BLOCKS + 1) * BLOCK];
        volume.write_blocks(&owner, 0, &data).unwrap();
        let mut objects = Vec::new();
        volume
            .prepare_volume_write(&owner, 2, &mut objects)
            .unwrap();
        let digest = blake3::hash(&data);
        let legacy_key = ObjectKey::from_name(
            [
                b"tidefs:volume-chunk:v1\0".as_slice(),
                id.as_bytes(),
                &0u64.to_le_bytes(),
                &2u64.to_le_bytes(),
                digest.as_bytes(),
            ]
            .concat(),
        );
        assert_eq!(objects[0], (legacy_key, data));
        let spans = volume_ranges::decode(&objects[1].1).unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].reference.object_key, legacy_key);
        assert_eq!(usize::from(spans[0].count), PAYLOAD_BLOCKS + 1);
        assert_eq!(spans[0].count, spans[0].object_blocks);
        assert_eq!(spans[0].offset, 0);
    }

    #[test]
    fn range_overwrite_retains_shared_allocations_without_copying_clean_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 75);
        let mut first = owner.open_volume("vol").unwrap();
        first
            .write_blocks(&owner, 0, &vec![0x71; VOLUME_CHUNK_SIZE])
            .unwrap();
        first.flush(&mut owner).unwrap();
        let leaf = lookup_volume_map(
            &owner.pool,
            first.root.map_root,
            first.root.geometry.map_level(),
            0,
        )
        .unwrap()
        .unwrap();
        let old_key = volume_leaf_spans(&owner.pool, leaf).unwrap()[0]
            .reference
            .object_key;
        owner.create_volume_snapshot("vol@before").unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        let before = owner.pool.pool_stats().used_bytes;
        volume.write_blocks(&owner, 7, &[0x27; 4096]).unwrap();
        volume.zero_blocks(&owner, 8, 1).unwrap();
        assert_eq!(
            volume.read_blocks(&owner, 6, 4).unwrap(),
            [
                vec![0x71; 4096],
                vec![0x27; 4096],
                vec![0; 4096],
                vec![0x71; 4096]
            ]
            .concat()
        );
        volume.flush(&mut owner).unwrap();
        let spent = owner.pool.pool_stats().used_bytes - before;
        assert!(spent < 64 * 1024, "small overwrite spent {spent} bytes");
        drop(volume);
        let mut owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(
            volume.read_blocks(&owner, 6, 4).unwrap(),
            [
                vec![0x71; 4096],
                vec![0x27; 4096],
                vec![0; 4096],
                vec![0x71; 4096]
            ]
            .concat()
        );
        let mut live_keys = Vec::new();
        collect_volume_root_object_keys(&owner.pool, &volume.root, &mut live_keys).unwrap();
        assert!(live_keys.contains(&old_key));
        owner.create_volume_clone("clone", "vol@before").unwrap();
        let clone = owner.open_volume("clone").unwrap();
        assert_eq!(
            clone.read_blocks(&owner, 6, 4).unwrap(),
            vec![0x71; 4 * 4096]
        );
        // A live allocation still straddles the proposed boundary. Unmap
        // that tail explicitly; shrinking must not discard mapped data.
        assert!(owner.resize_volume("vol", 8 * 4096).is_err());
        let mut volume = owner.open_volume("vol").unwrap();
        volume.zero_blocks(&owner, 8, (VOLUME_CHUNK_SIZE / 4096 - 8) as u64).unwrap();
        volume.flush(&mut owner).unwrap();
        owner.resize_volume("vol", 8 * 4096).unwrap();
        owner.resize_volume("vol", 16 * 4096).unwrap();
        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(
            volume.read_blocks(&owner, 6, 4).unwrap(),
            [vec![0x71; 4096], vec![0x27; 4096], vec![0; 8192]].concat()
        );
    }

    #[test]
    fn semantic_root_conflict_refuses_before_any_volume_dependency_appends() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 77);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x51; 8192]).unwrap();
        volume.flush(&mut owner).unwrap();
        let old = volume.committed_reference;
        volume.write_blocks(&owner, 0, &[0x77; 4096]).unwrap();
        let generation = next_generation(volume.root.generation).unwrap();
        let mut abandoned = Vec::new();
        let map_root = volume
            .prepare_volume_write(&owner, generation, &mut abandoned)
            .unwrap();
        let candidate = VolumeRoot {
            generation,
            map_root,
            ..volume.root.clone()
        };
        let semantic = make_dataset_root_ref(
            id,
            DatasetRootKind::Volume,
            generation,
            &encode_volume_root(&candidate),
        );
        owner
            .pool
            .put(
                DeviceIoClass::Data,
                semantic.object_key,
                b"conflicting immutable bytes",
            )
            .unwrap();
        let before = owner.pool.raw_member_next_records();
        assert!(matches!(
            volume.flush(&mut owner),
            Err(PoolRuntimeError::Store(_))
        ));
        assert_eq!(owner.pool.raw_member_next_records(), before);
        assert_eq!(owner.dataset_root(id), Some(old));
        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 0, 2).unwrap(), [0x51; 8192]);
    }

    #[cfg(feature = "root-sync-fault")]
    #[test]
    fn local_volume_flush_refuses_further_appends_after_uncertain_root() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 74);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x35; 8192]).unwrap();
        volume.flush(&mut owner).unwrap();
        let prior = volume.committed_reference;
        volume.write_blocks(&owner, 0, &[0x46; 4096]).unwrap();
        owner.fail_next_root_sync_for_test(std::io::Error::other("injected root sync failure"));
        assert!(matches!(
            volume.flush(&mut owner),
            Err(PoolRuntimeError::PublicationOutcomeUncertain(_))
        ));
        assert_eq!(volume.committed_reference, prior);
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x46; 4096]);
        let after = owner.pool.raw_member_next_records();
        assert!(matches!(
            volume.flush(&mut owner),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert_eq!(owner.pool.raw_member_next_records(), after);
        let reopened = reopen(owner);
        let live = reopened.open_volume("vol").unwrap();
        let expected = if live.committed_reference == prior {
            0x35
        } else {
            0x46
        };
        assert_eq!(live.read_blocks(&reopened, 0, 1).unwrap(), [expected; 4096]);
        assert_eq!(live.read_blocks(&reopened, 1, 1).unwrap(), [0x35; 4096]);
    }

    #[cfg(feature = "root-sync-fault")]
    #[test]
    fn uncertain_pool_property_change_keeps_the_last_confirmed_value_and_fences_writes() {
        use tidefs_dataset_properties::{PropertyKey, PropertyValue, WRITE_WORKERS_PROPERTY};

        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "sibling", 101);
        let mut sibling = owner.open_volume_export("sibling").unwrap();
        sibling.write_blocks(&owner, 0, &[0x35; 4096]).unwrap();
        sibling.flush(&mut owner).unwrap();
        let property = PropertyKey::new(WRITE_WORKERS_PROPERTY);
        let mut props = owner.pool_properties().clone();
        props.set_local(property.clone(), PropertyValue::U64(2));
        owner.replace_pool_properties(props).unwrap();
        let mut proposed = owner.pool_properties().clone();
        proposed.set_local(property.clone(), PropertyValue::U64(3));
        owner.fail_next_root_sync_for_test(std::io::Error::other("injected root sync failure"));
        assert!(matches!(
            owner.replace_pool_properties(proposed.clone()),
            Err(PoolRuntimeError::PublicationOutcomeUncertain(_))
        ));
        let frontier = owner.pool.raw_member_next_records();
        assert_eq!(owner.pool_properties().get(&property).unwrap().value, PropertyValue::U64(2));
        assert!(matches!(
            owner.replace_pool_properties(proposed),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert!(matches!(
            sibling.write_blocks(&owner, 0, &[0x46; 4096]),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        drop(sibling);
        let reopened = reopen(owner);
        assert!(matches!(reopened.pool_properties().get(&property).unwrap().value, PropertyValue::U64(2 | 3)));
        let sibling = reopened.open_volume("sibling").unwrap();
        assert_eq!(sibling.read_blocks(&reopened, 0, 1).unwrap(), [0x35; 4096]);
    }

    #[cfg(feature = "root-sync-fault")]
    #[test]
    fn uncertain_pool_publication_fences_clean_sibling_volume() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        #[cfg(target_os = "linux")]
        let observers = owner.import_dependencies();
        create_volume(&mut owner, "active", 101);
        create_volume(&mut owner, "sibling", 102);
        let mut active = owner.open_volume_export("active").unwrap();
        let mut sibling = owner.open_volume_export("sibling").unwrap();
        sibling.write_blocks(&owner, 0, &[0x35; 4096]).unwrap();
        sibling.flush(&mut owner).unwrap();
        active.write_blocks(&owner, 0, &[0x46; 4096]).unwrap();
        #[cfg(target_os = "linux")]
        assert!(!observers.unavailable(None));
        owner.fail_next_root_sync_for_test(std::io::Error::other("injected root sync failure"));
        assert!(matches!(
            active.flush(&mut owner),
            Err(PoolRuntimeError::PublicationOutcomeUncertain(_))
        ));
        let frontier = owner.pool.raw_member_next_records();
        let reservations = owner.pending_payload.total();
        #[cfg(target_os = "linux")]
        assert!(observers.unavailable(None));
        assert!(matches!(
            sibling.flush(&mut owner),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert!(matches!(
            sibling.write_blocks(&owner, 0, &[0x57; 4096]),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert!(matches!(
            sibling.zero_blocks(&owner, 0, 1),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert_eq!(owner.pending_payload.total(), reservations);
        assert_eq!(sibling.read_blocks(&owner, 0, 1).unwrap(), [0x35; 4096]);
        drop((active, sibling));

        let mut owner = reopen(owner);
        #[cfg(target_os = "linux")]
        assert!(observers.unavailable(None) && !owner.import_dependencies().unavailable(None));
        let mut sibling = owner.open_volume_export("sibling").unwrap();
        assert_eq!(sibling.read_blocks(&owner, 0, 1).unwrap(), [0x35; 4096]);
        sibling.write_blocks(&owner, 0, &[0x57; 4096]).unwrap();
        sibling.flush(&mut owner).unwrap();
        drop(sibling);
        let owner = reopen(owner);
        let sibling = owner.open_volume("sibling").unwrap();
        assert_eq!(sibling.read_blocks(&owner, 0, 1).unwrap(), [0x57; 4096]);
    }

    #[test]
    fn pool_capacity_tracks_volume_publication_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 61);
        let before = owner.physical_capacity().unwrap();

        let mut volume = owner.open_volume("vol").unwrap();
        volume
            .write_blocks(&owner, 0, &vec![0x5a; 2 * VOLUME_CHUNK_SIZE])
            .unwrap();
        volume.flush(&mut owner).unwrap();

        let committed = owner.physical_capacity().unwrap();
        assert_eq!(committed.total_bytes, before.total_bytes);
        assert!(committed.used_bytes > before.used_bytes);
        assert!(committed.available_bytes < before.available_bytes);

        let frontier = owner.pool.raw_member_next_records();
        let reopened = reopen(owner);
        assert_eq!(reopened.pool.raw_member_next_records(), frontier);
        let recovered = reopened.physical_capacity().unwrap();
        assert_eq!(recovered.total_bytes, committed.total_bytes);
        assert_eq!(recovered.used_bytes, committed.used_bytes);
        assert_eq!(recovered.object_count, committed.object_count);
        // Reopening burns any unused receipt generations in the last durable
        // reservation. Admission may need to budget a new generation marker
        // on the next append, even though no object or record was lost.
        assert!(recovered.available_bytes <= committed.available_bytes);
        assert!(recovered.available_bytes > 0);
        let reopened_volume = reopened.open_volume("vol").unwrap();
        assert_eq!(
            reopened_volume.read_blocks(&reopened, 0, 1).unwrap(),
            [0x5a; 4096]
        );
    }

    #[test]
    fn mirrored_volumes_fund_both_sync_orders_at_the_watermark() {
        for reverse in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
            for (image, size) in images.iter().zip([16, 20]) {
                OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                    .set_len(size << 20).unwrap();
            }
            let mut owner = PoolRuntime::open_block_devices(
                dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
                &StoreOptions::default(),
            ).unwrap();
            create_volume(&mut owner, "left", 31);
            create_volume(&mut owner, "right", 32);
            let mut left = owner.open_volume_export("left").unwrap();
            let mut right = owner.open_volume_export("right").unwrap();
            left.write_blocks(&owner, 0, &[1; 4096]).unwrap();
            let held = left.claim.reserved_bytes();
            let free = owner.pool().pool_stats().available_bytes;
            let births = owner.pool().raw_member_next_records();
            // Equal writes on two volumes, each copied to both members.
            let floor = free - 4 * held;
            owner.pool_mut().set_low_watermark_bytes(floor + 1);
            assert!(matches!(
                right.write_blocks(&owner, 0, &[2; 4096]),
                Err(PoolRuntimeError::PhysicalNoSpace { .. })
            ));
            assert_eq!(owner.pending_payload.total(), held);
            assert_eq!(owner.pool().raw_member_next_records(), births);
            assert_eq!(right.read_blocks(&owner, 0, 1).unwrap(), [0; 4096]);
            owner.pool_mut().set_low_watermark_bytes(floor);
            right.write_blocks(&owner, 0, &[2; 4096]).unwrap();
            assert_eq!(owner.pending_payload.total(), 2 * held);
            let (first, last) = if reverse { (right, left) } else { (left, right) };
            for mut volume in [first, last] {
                volume.flush(&mut owner).unwrap();
                assert!(owner.pool().pool_stats().available_bytes >= floor);
            }
            assert_eq!(owner.pending_payload.total(), 0);
            let owner = reopen(owner);
            for (name, value) in [("left", 1), ("right", 2)] {
                let volume = owner.open_volume(name).unwrap();
                assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [value; 4096]);
            }
        }
    }

    #[test]
    fn volume_admission_shares_map_parents_but_not_sibling_claims() {
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "alpha", 31);
        create_volume(&mut pool, "beta", 32);
        let mut alpha = pool.open_volume_export("alpha").unwrap();
        let mut beta = pool.open_volume_export("beta").unwrap();
        let second = (VOLUME_CHUNK_SIZE / 4096) as u64;
        alpha.write_blocks(&pool, 0, &[1; 4096]).unwrap();
        beta.write_blocks(&pool, 0, &[3; 4096]).unwrap();
        assert_eq!(alpha.range_append_bytes, beta.range_append_bytes);
        let prior = alpha.claim.reserved_bytes();
        let sibling = beta.claim.reserved_bytes();
        // This geometry has one level-zero parent. Its price after admitting
        // the second leaf must equal the price with just the first leaf.
        assert_eq!(alpha.root.geometry.map_level(), 0);
        let plan = prior + alpha.range_append_bytes;
        let free = pool.pool().pool_stats().available_bytes;
        let frontier = pool.pool().raw_member_next_records();
        pool.pool_mut().set_low_watermark_bytes(free - sibling - plan + 1);
        assert!(matches!(
            alpha.write_blocks(&pool, second, &[2; 4096]),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })
        ));
        assert_eq!(alpha.read_blocks(&pool, second, 1).unwrap(), [0; 4096]);
        assert_eq!(pool.pool().raw_member_next_records(), frontier);
        assert_eq!(pool.pending_payload.total(), prior + sibling);
        pool.pool_mut().set_low_watermark_bytes(free - sibling - plan);
        alpha.write_blocks(&pool, second, &[2; 4096]).unwrap();
        assert_eq!(pool.pending_payload.total(), plan + sibling);
        alpha.flush(&mut pool).unwrap();
        assert_eq!(pool.pending_payload.total(), sibling);
        pool.pool_mut().set_low_watermark_bytes(0);
        beta.flush(&mut pool).unwrap();
        drop((alpha, beta));
        let pool = reopen(pool);
        let alpha = pool.open_volume("alpha").unwrap();
        assert_eq!(alpha.read_blocks(&pool, 0, 1).unwrap(), [1; 4096]);
        assert_eq!(alpha.read_blocks(&pool, second, 1).unwrap(), [2; 4096]);
        assert_eq!(
            pool.open_volume("beta")
                .unwrap()
                .read_blocks(&pool, 0, 1)
                .unwrap(),
            [3; 4096]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn projected_files_require_exact_funding_and_an_explained_issuance_clock() {
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        pool.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 9, b"predecessor",
        ).unwrap();
        let mut file = pool.payload_claim();
        let price = pool.canonical_root_append_cost() + 4096;
        file.replace_filesystem(&pool, ROOT_DATASET_ID, 0, std::iter::empty(), price, true).unwrap();
        let before = pool.pool().raw_member_next_records();
        // B was accepted before the previous checkpoint and overwritten
        // again after C. C is ready. B alone still owns its grant.
        let batch = || FileBatch { selected: 9, issued: 10, live: 12, writes: 3, bytes: 8192,
            pending: 1, close_ticks: 1, successor_limit: 2 };
        fn edits(paid: &PayloadClaim) -> [Option<FileEdit<'_>>; 2] {
            [Some(FileEdit { file: FileVersion { inode: 3, birth: 1, base: 6, version: 12 },
                first: 7, writes: 2, inherited: 1, bytes: 4096, pending: Some(paid) }),
             Some(FileEdit { file: FileVersion { inode: 4, birth: 1, base: 5, version: 11 },
                first: 11, writes: 1, inherited: 0, bytes: 4096, pending: None })]
        }
        let plan = pool.partition_files(ROOT_DATASET_ID, batch(), edits(&file).into_iter()).unwrap();
        assert_eq!(plan.deferred(), &[3]);
        assert_eq!((plan.selected(), plan.successor()), (11, 12));
        assert_eq!((plan.pending_writes(), plan.pending_bytes()), (2, 4096));
        assert!(plan.retains(&pool, &file));
        for bad in [FileBatch { selected: 8, ..batch() }, FileBatch { live: 13, ..batch() },
            FileBatch { issued: 9, ..batch() }, FileBatch { close_ticks: 2, ..batch() },
            FileBatch { writes: 4, ..batch() }, FileBatch { bytes: 4096, ..batch() },
            FileBatch { successor_limit: 1, ..batch() }, FileBatch { live: u64::MAX, ..batch() }]
        {
            assert!(pool.partition_files(ROOT_DATASET_ID, bad, edits(&file).into_iter()).is_none());
        }
        let mut duplicate = edits(&file);
        duplicate[1].as_mut().unwrap().file.inode = 3;
        assert!(pool.partition_files(ROOT_DATASET_ID, batch(), duplicate.into_iter()).is_none());
        let mut stale = edits(&file);
        stale[0].as_mut().unwrap().inherited = 0;
        assert!(pool.partition_files(ROOT_DATASET_ID, batch(), stale.into_iter()).is_none());
        let unpriced = pool.payload_claim();
        assert!(pool.partition_files(ROOT_DATASET_ID, batch(), edits(&unpriced).into_iter()).is_none());
        let other_dir = tempfile::tempdir().unwrap();
        let other = runtime(other_dir.path());
        assert!(!plan.retains(&other, &file));
        file.replace_filesystem(&pool, ROOT_DATASET_ID, 0, std::iter::empty(), price + 4096, true).unwrap();
        assert!(!plan.retains(&pool, &file));
        drop(file);
        assert_eq!(pool.pending_payload.total(), 0);
        assert_eq!(pool.pool().raw_member_next_records(), before);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn group_offer_requires_the_requested_revision_and_unspent_grants() {
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        pool.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let dataset = *ROOT_DATASET_ID.as_bytes();
        let fund = || {
            let mut claim = pool.payload_claim();
            claim.replace_filesystem(&pool, ROOT_DATASET_ID, 0, std::iter::empty(),
                pool.canonical_root_append_cost() + 4096, false).unwrap();
            claim
        };
        let (mut a, b) = (fund(), fund());
        let first = FileVersion { inode: 3, birth: 1, version: 7, base: 2 };
        let last = FileVersion { inode: 9, birth: 2, version: 6, base: 1 };
        let offer = |target, claim: &PayloadClaim| pool.offer_file_group(dataset, Some(7), target,
            [Some((first, claim)), Some((last, &b))].into_iter()).unwrap();
        let before = pool.pool().raw_member_next_records();
        let paid = pool.pending_payload.total();
        assert!(offer(FileVersion { version: 5, ..last }, &a).is_none());
        let busy = a.pin_file(&pool).unwrap().unwrap();
        assert!(offer(last, &a).is_none());
        assert!(!pool.import_dependencies().materializing(dataset));
        drop(busy);
        let drain = offer(last, &a).unwrap();
        assert_eq!(drain.batch(0).1, 2);
        assert!(offer(first, &a).is_none());
        drop(drain);
        assert!(!pool.import_dependencies().materializing(dataset));
        assert_eq!(pool.pending_payload.total(), paid);
        assert_eq!(pool.pool().raw_member_next_records(), before);
        assert!(!FileDrain::fits_group(1) && !FileDrain::fits_group(FileDrain::WIDTH + 1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_open_root_covers_live_claims_but_never_supersedes_a_drain() {
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        pool.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let dataset = *ROOT_DATASET_ID.as_bytes();
        let paid = StagedFileCheckpoint::try_metadata_group(&pool).unwrap().unwrap();
        let price = pool.pending_payload.total();
        let before = pool.pool().raw_member_next_records();
        let mut file = pool.payload_claim();
        file.replace_filesystem(&pool, ROOT_DATASET_ID, 0, std::iter::empty(),
            pool.canonical_root_append_cost() + 4096, false).unwrap();
        assert!(paid.covers_open_files(&pool, dataset, [&file].into_iter()));
        assert!(!paid.covers_open_files(&pool, [9; 16], [&file].into_iter()));
        let unpaid = pool.payload_claim();
        assert!(!paid.covers_open_files(&pool, dataset, [&file, &unpaid].into_iter()));
        let rows = std::iter::once(Some((FileVersion { inode: 9, birth: 1, version: 2, base: 1 }, &file)));
        let mut drain = pool.begin_file_drain(dataset, None, rows).unwrap().unwrap();
        assert!(!paid.covers_open_files(&pool, dataset, [&file].into_iter()));
        let body = file.into_staged_checkpoint();
        drain.record_join(13, 0, 1);
        assert!(!body.covers_open_files(&pool, dataset, std::iter::empty()));
        drop(body);
        assert!(!drain.handoff(dataset, FileDrainHandoff::Publishing(14)));
        assert!(drain.handoff(dataset, FileDrainHandoff::Publishing(13)));
        drop(drain);
        assert_eq!(pool.import_dependencies().abandoned_drain(), None);
        assert!(pool.import_dependencies().permits(dataset, None));
        assert_eq!(pool.pending_payload.total(), price);
        assert_eq!(pool.pool().raw_member_next_records(), before);
        drop(paid);
        assert_eq!(pool.pending_payload.total(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ordinary_metadata_debit_is_exclusive_and_restored_on_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let price = owner.canonical_root_append_cost()
            + tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES;
        let free = owner.pool().pool_stats().available_bytes;
        let before = owner.pool().raw_member_next_records();
        owner.pool_mut().set_low_watermark_bytes(free - price + 1);
        assert!(StagedFileCheckpoint::try_metadata_group(&owner).unwrap().is_none());
        assert_eq!(owner.pending_payload.total(), 0);
        owner.pool_mut().set_low_watermark_bytes(free - price);
        let mut hold = StagedFileCheckpoint::try_metadata_group(&owner).unwrap().unwrap();
        assert!(hold.funds_metadata_group());
        assert_eq!(owner.pending_payload.total(), price);
        assert!(StagedFileCheckpoint::try_metadata_group(&owner).unwrap().is_none());
        let mut other = owner.payload_claim();
        assert!(matches!(other.replace(&owner, 1, 1), Err(PoolRuntimeError::PhysicalNoSpace { .. })));
        {
            let _publishing = hold.replacing();
            assert_eq!(owner.pending_payload.total(), 0);
        }
        assert_eq!(owner.pending_payload.total(), price);
        drop(hold);
        assert_eq!(owner.pending_payload.total(), 0);
        assert_eq!(before, owner.pool().raw_member_next_records());
        owner.pool_mut().set_low_watermark_bytes(0);
        create_volume(&mut owner, "peer", 29);
        assert!(StagedFileCheckpoint::try_metadata_group(&owner).unwrap().is_none());
    }

    #[test]
    fn late_peer_preserves_staged_filesystem_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "peer", 29);
        assert!(pool.can_protect_coupled_raw_root());
        let root = pool.pending_payload.root_price();
        let allowance = tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES;
        let mut volume = pool.open_volume_export("peer").unwrap();
        volume.write_blocks(&pool, 0, &[0x41; 4096]).unwrap();
        let peer = volume.claim.reserved_bytes();
        drop(volume);
        let mut file = pool.payload_claim();
        file.replace_filesystem(&pool, ROOT_DATASET_ID, 0, std::iter::empty(), root + 4096, false).unwrap();
        let mut staged = file.into_staged_checkpoint();
        assert_eq!(pool.pending_payload.total(), root);
        let free = pool.pool().pool_stats().available_bytes;
        let frontier = pool.pool().raw_member_next_records();
        let mut volume = pool.open_volume_export("peer").unwrap();
        pool.pool_mut().set_low_watermark_bytes(free - root - peer - allowance + 1);
        assert!(matches!(volume.write_blocks(&pool, 0, &[0x41; 4096]),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })));
        assert_eq!(pool.pool().raw_member_next_records(), frontier);
        assert_eq!(pool.pending_payload.total(), root);
        assert_eq!(volume.read_blocks(&pool, 0, 1).unwrap(), [0; 4096]);

        pool.pool_mut().set_low_watermark_bytes(free - root - peer - allowance);
        volume.write_blocks(&pool, 0, &[0x41; 4096]).unwrap();
        assert_eq!(pool.pending_payload.protected_turn_floor(), Some(root + peer + allowance));
        // The file's exclusive turn replaces its own staged allowance only.
        {
            let _replaced = staged.replacing();
            assert_eq!(pool.pending_payload.protected_turn_floor(), Some(peer));
        }
        assert_eq!(pool.pending_payload.protected_turn_floor(), Some(root + peer + allowance));
        volume.flush(&mut pool).unwrap();
        assert_eq!(pool.pending_payload.protected_turn_floor(), Some(root));
        drop(staged);
        drop(volume);
        let pool = reopen(pool);
        assert_eq!(pool.open_volume("peer").unwrap().read_blocks(&pool, 0, 1).unwrap(), [0x41; 4096]);
    }

    #[test]
    fn sibling_claims_survive_refusal_and_release_only_their_own_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "alpha", 31);
        create_volume(&mut pool, "beta", 32);
        // The configured watermark applies to allocator free bytes. Raw append
        // credit independently withholds space for metadata and close.
        let free = pool.pool().pool_stats().available_bytes;
        let chunk = VOLUME_CHUNK_SIZE as u64;

        let mut a = pool.open_volume_export("alpha").unwrap();
        let mut b = pool.open_volume_export("beta").unwrap();
        let before = pool.physical_capacity().unwrap();
        let block = [1; 4096];
        a.write_blocks(&pool, 0, &block).unwrap();
        let one = pool.pending_payload.total();
        assert!((4096..chunk).contains(&one));
        a.zero_blocks(&pool, 0, 1).unwrap();
        assert_eq!(pool.pending_payload.total(), 0);
        pool.pool_mut().set_low_watermark_bytes(free - 2 * one);
        a.write_blocks(&pool, 0, &[1; 4096]).unwrap();
        a.write_blocks(&pool, 0, &[2; 4096]).unwrap();
        let blocks = chunk / 4096;
        b.write_blocks(&pool, blocks - 1, &[3; 4096]).unwrap();
        assert_eq!(pool.pending_payload.total(), 2 * one);
        let held = pool.physical_capacity().unwrap();
        assert_eq!(before.available_bytes - held.available_bytes, 2 * one);
        assert_eq!(held.total_bytes, before.total_bytes);
        assert_eq!(held.used_bytes, before.used_bytes);
        assert_eq!(held.object_count, before.object_count);
        // A plan made before Pool entry cannot spend a sibling's credit.
        let growth = [7; 8192];
        let planned = b.plan_local_write(blocks - 2, ClassifiedVolumeWrite::classify(&growth));
        assert!(planned.planned.is_some());
        assert!(matches!(
            planned.write_releasing_owner(&pool, |guard| *guard),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })
        ));
        assert_eq!(pool.pending_payload.total(), 2 * one);
        assert_eq!(
            b.read_blocks(&pool, blocks - 2, 2).unwrap(),
            [vec![0; 4096], vec![3; 4096]].concat()
        );
        // Planning both leaves of an empty map cannot bypass combined admission.
        let crossing = [4; 8192];
        let mixed = b.plan_local_write(blocks - 1, ClassifiedVolumeWrite::classify(&crossing));
        assert_eq!(mixed.planned.as_ref().map(Vec::len), Some(2));
        assert!(matches!(
            mixed.write_releasing_owner(&pool, |guard| *guard),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })
        ));
        assert_eq!(pool.pending_payload.total(), 2 * one);
        assert_eq!(
            b.read_blocks(&pool, blocks - 1, 2).unwrap(),
            [vec![3; 4096], vec![0; 4096]].concat()
        );
        assert!(matches!(
            pool.ensure_physical_capacity(4096),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })
        ));
        a.zero_blocks(&pool, 0, blocks).unwrap();
        assert_eq!(pool.pending_payload.total(), one);
        assert_eq!(
            pool.physical_capacity().unwrap().available_bytes,
            before.available_bytes - one
        );
        let rewrite = [5; 4096];
        let planned = b.plan_local_write(blocks - 1, ClassifiedVolumeWrite::classify(&rewrite));
        assert!(planned.planned.is_some());
        planned.write_releasing_owner(&pool, |guard| *guard).unwrap();
        assert_eq!(pool.pending_payload.total(), one);
        assert_eq!(b.read_blocks(&pool, blocks - 1, 1).unwrap(), rewrite);
        b.write_blocks(&pool, blocks - 1, &[4; 8192]).unwrap();
        drop(a);
        assert_eq!(
            pool.pending_payload.total(),
            b.commit_bound(&pool, 2).unwrap() + b.range_append_bytes
        );
        let other_dir = tempfile::tempdir().unwrap();
        let other = runtime(other_dir.path());
        assert!(matches!(
            b.write_blocks(&other, 0, &[8; 4096]),
            Err(PoolRuntimeError::StaleVolumeHandle(_))
        ));
        assert_eq!(other.pending_payload.total(), 0);
        pool.pool_mut().set_low_watermark_bytes(0);
        b.flush(&mut pool).unwrap();
        assert_eq!(pool.pending_payload.total(), 0);
        b.write_blocks(&pool, 0, &[9; 4096]).unwrap();
        drop(b);
        assert_eq!(pool.pending_payload.total(), 0);
        let pool = reopen(pool);
        let b = pool.open_volume("beta").unwrap();
        assert_eq!(b.read_blocks(&pool, 0, 1).unwrap(), vec![0; 4096]);
        assert_eq!(b.read_blocks(&pool, blocks - 1, 2).unwrap(), vec![4; 8192]);
    }

    #[test]
    fn planned_mounted_pair_rejects_malformed_second_leaf_without_admission() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let start = u64::from(BLOCKS) - 1;
        let prior = [1; 2 * BLOCK];
        volume.write_blocks(&pool, start, &prior).unwrap();
        volume.flush(&mut pool).unwrap();
        let bytes = [2; 2 * BLOCK];
        let mut capture = volume
            .plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes))
            .capture_fresh_leaves(&pool)
            .unwrap();
        assert_eq!(capture.leaves.len(), 2);
        capture.leaves[1].1.as_mut().unwrap().clear();
        assert!(matches!(capture.prepare(), Err(PoolRuntimeError::InvalidVolume("bad sparse volume leaf header"))));
        assert!(volume.dirty_ranges.is_empty());
        assert_eq!(pool.pending_payload.total(), 0);
        assert_eq!(volume.read_blocks(&pool, start, 2).unwrap(), prior);
    }

    #[test]
    fn planned_mounted_committed_leaf_rechecks_predecessor_and_keeps_neighbors() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let id = create_volume(&mut pool, "vol", 7);
        let mut seed = pool.open_volume("vol").unwrap();
        seed.write_blocks(&pool, 0, &[1; 4 * BLOCK]).unwrap();
        seed.flush(&mut pool).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        let bytes = [[0; BLOCK], [2; BLOCK]].concat();
        let plan = volume.plan_local_write(1, ClassifiedVolumeWrite::classify(&bytes));
        let captured = plan.capture_fresh_leaves(&pool).unwrap();
        assert!(captured.leaves[0].1.is_some());
        let mut different = pool.dataset_root(id).unwrap();
        different.object_key = ObjectKey::from_name(b"different selected volume root");
        let predecessor = pool.root.dataset_roots.insert(id, different).unwrap();
        assert!(matches!(captured.prepare().unwrap().write_releasing_owner(&pool, |guard| *guard),
            Err(PoolRuntimeError::StaleVolumeHandle(stale)) if stale == id));
        pool.root.dataset_roots.insert(id, predecessor);
        assert!(volume.dirty_ranges.is_empty());
        assert_eq!(pool.pending_payload.total(), 0);

        volume
            .plan_local_write(1, ClassifiedVolumeWrite::classify(&bytes))
            .capture_fresh_leaves(&pool)
            .unwrap()
            .prepare()
            .unwrap()
            .write_releasing_owner(&pool, |guard| *guard)
            .unwrap();
        let expected = [[1; BLOCK], [0; BLOCK], [2; BLOCK], [1; BLOCK]].concat();
        assert_eq!(volume.read_blocks(&pool, 0, 4).unwrap(), expected);
        volume.flush(&mut pool).unwrap();
        drop(volume);
        let pool = reopen(pool);
        assert_eq!(pool.open_volume("vol").unwrap().read_blocks(&pool, 0, 4).unwrap(), expected);
    }

    #[test]
    fn planned_mounted_pinned_leaf_refuses_a_replaced_birth_before_admission() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let id = create_volume(&mut pool, "vol", 7);
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, 0, &[1; 4 * BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.root.map_root.unwrap();
        let leaf = lookup_volume_map(pool.pool(), Some(map), 0, 0).unwrap().unwrap().object_key;
        let parent_birth = pool.pool().raw_receipt_identity(DeviceIoClass::Data, map.object_key).unwrap();
        let bytes = [[0; BLOCK], [2; BLOCK]].concat();
        let LocalVolumeLeafAdmission::Pinned(pinned) = volume
            .plan_local_write(1, ClassifiedVolumeWrite::classify(&bytes))
            .pin_fresh_leaves(&pool)
            .unwrap()
        else {
            panic!("expected one pinned leaf");
        };
        let read = pinned.read();
        assert!(read.verified.is_some());
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, leaf, b"other bytes").unwrap();
        assert_eq!(pool.pool().raw_receipt_identity(DeviceIoClass::Data, map.object_key), Some(parent_birth));
        let root = pool.dataset_root(id).unwrap();
        let frontier = pool.pool().raw_member_next_records();
        let plan = read.finish(&pool).unwrap();
        assert!(plan.can_capture_fresh_leaves());
        assert!(matches!(plan.capture_fresh_leaves(&pool), Err(PoolRuntimeError::CorruptRoot(_))));
        assert!(volume.dirty_ranges.is_empty());
        assert_eq!(pool.pending_payload.total(), 0);
        assert_eq!(pool.dataset_root(id).unwrap(), root);
        assert_eq!(pool.pool().raw_member_next_records(), frontier);
    }

    #[test]
    fn planned_mounted_shared_branch_pair_discards_both_plans_when_second_birth_changes() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let id = DatasetId::from_bytes([7; 16]);
        let branch_start = 256 * u64::from(BLOCKS);
        pool.create_volume("vol", id, (branch_start + 2 * u64::from(BLOCKS)) * BLOCK as u64,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        let start = branch_start + u64::from(BLOCKS) - 1;
        let old = [1; 2 * BLOCK];
        volume.write_blocks(&pool, start, &old).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.root.map_root.unwrap();
        let leaf = lookup_volume_map(pool.pool(), Some(map), 1, 257).unwrap().unwrap().object_key;
        let replacement = [2; 2 * BLOCK];
        let write = ClassifiedVolumeWrite::classify(&replacement);
        let LocalVolumeLeafAdmission::Pinned(pinned) = volume
            .plan_local_write(start, write)
            .pin_fresh_leaves(&pool).unwrap()
        else { panic!("expected two pinned leaves"); };
        let read = pinned.read();
        let leaves = &read.singleton_path().leaves;
        assert!(leaves.iter().all(|leaf| leaf.as_ref().unwrap().birth.is_some()));
        let root = pool.dataset_root(id).unwrap();
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, leaf, b"other bytes").unwrap();
        let frontier = pool.pool().raw_member_next_records();
        let guarded = read.finish(&pool).unwrap();
        assert_eq!(guarded.fresh_leaf_ranges().count(), 2);
        assert!(matches!(guarded.capture_fresh_leaves(&pool), Err(PoolRuntimeError::CorruptRoot(_))));
        assert!(volume.dirty_ranges.is_empty());
        assert_eq!(pool.pending_payload.total(), 0);
        assert_eq!(pool.dataset_root(id).unwrap(), root);
        assert_eq!(pool.pool().raw_member_next_records(), frontier);
        assert_eq!(volume.read_blocks(&pool, start, 1).unwrap(), old[..BLOCK]);
    }

    #[test]
    fn planned_mounted_and_standalone_two_level_edit_rechecks_hole_branch() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let id = DatasetId::from_bytes([7; 16]);
        let start = 256 * u64::from(BLOCKS);
        pool.create_volume("vol", id, (start + 2 * u64::from(BLOCKS)) * BLOCK as u64,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, start, &[1; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.root.map_root.unwrap();
        let root_bytes = load_immutable_ref(pool.pool(), map).unwrap();
        let branch = select_volume_map_child(&root_bytes, 1, 1).unwrap().unwrap().object_key;
        let replacement = [2; BLOCK];
        let write = ClassifiedVolumeWrite::classify(&replacement);

        for (block, branch_present, leaf_present) in [(0, false, false), (start, true, true)] {
            let LocalVolumeLeafAdmission::Pinned(pinned) = volume
                .plan_local_write(block, write).pin_fresh_leaves(&pool).unwrap()
            else { panic!("expected a pinned map path"); };
            let read = pinned.read();
            let path = read.singleton_path();
            assert_eq!(path.branches[0].is_some(), branch_present);
            assert_eq!(path.leaves[0].as_ref().unwrap().birth.is_some(), leaf_present);
            assert!(!read.finish(&pool).unwrap().can_capture_fresh_leaves());
        }

        let LocalVolumeLeafAdmission::Pinned(pinned) = volume
            .plan_local_write(start + u64::from(BLOCKS), write).pin_fresh_leaves(&pool).unwrap()
        else { panic!("expected a pinned hole"); };
        let read = pinned.read();
        let path = read.singleton_path();
        assert!(path.branches[0].is_some() && path.leaves[0].as_ref().unwrap().birth.is_none());
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, branch, b"other bytes").unwrap();
        let frontier = pool.pool().raw_member_next_records();
        let root = pool.dataset_root(id).unwrap();
        let guarded = read.finish(&pool).unwrap();
        assert!(guarded.can_capture_fresh_leaves());
        assert!(matches!(guarded.capture_fresh_leaves(&pool), Err(PoolRuntimeError::CorruptRoot(_))));
        assert!(volume.dirty_ranges.is_empty());
        assert_eq!(pool.pending_payload.total(), 0);
        assert_eq!(pool.pool().raw_member_next_records(), frontier);
        assert_eq!(pool.dataset_root(id).unwrap(), root);
    }

    #[test]
    fn planned_mounted_two_paths_reject_replaced_second_branch() {
        for (root_level, split_level) in [(1, 1), (2, 2), (3, 3), (4, 2), (5, 1), (5, 2), (5, 3), (5, 4), (5, 5)] {
            check_replaced_second_branch(root_level, split_level);
        }
    }

    fn check_replaced_second_branch(level: u8, split_level: u8) {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let id = DatasetId::from_bytes([7; 16]);
        let boundary = (1_u64 << (split_level * 8)) * u64::from(BLOCKS);
        let capacity = ((1_u64 << (level * 8)) + 1) * u64::from(BLOCKS) * BLOCK as u64;
        pool.create_volume("vol", id, capacity,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        let start = boundary - 1;
        let old = [1; 2 * BLOCK];
        volume.write_blocks(&pool, start, &old).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.root.map_root.unwrap();
        // Replace the deepest interior node on the right, not its leaf or root.
        let mut second = map;
        for parent_level in (1..=level).rev() {
            let bytes = load_immutable_ref(pool.pool(), second).unwrap();
            let digit = u8::from(parent_level == split_level);
            second = select_volume_map_child(&bytes, parent_level, digit).unwrap().unwrap();
        }
        let write = ClassifiedVolumeWrite::classify(&[2; 2 * BLOCK]);
        if level == PreparedMemberNodeWalk::MAX_PATH_LEVEL {
            let LocalVolumeLeafAdmission::Pinned(pinned) = volume
                .plan_local_write(start + 1, write).pin_fresh_leaves(&pool).unwrap()
            else { panic!("expected one pinned path at maximum depth"); };
            let read = pinned.read();
            assert_eq!(read.singleton_path().branches.iter().flatten().count(), usize::from(level));
            assert!(!read.finish(&pool).unwrap().can_capture_fresh_leaves());
        }
        let LocalVolumeLeafAdmission::Pinned(pinned) = volume
            .plan_local_write(start, write).pin_fresh_leaves(&pool).unwrap()
        else { panic!("expected two pinned branches"); };
        let read = pinned.read();
        let path = read.singleton_path();
        assert_eq!(path.branches.iter().flatten().count(), usize::from(level + split_level));
        assert!(path.leaves.iter().all(|leaf| leaf.as_ref().unwrap().birth.is_some()));
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, second.object_key, b"other bytes").unwrap();
        let root = pool.dataset_root(id).unwrap();
        let frontier = pool.pool().raw_member_next_records();
        let guarded = read.finish(&pool).unwrap();
        assert_eq!(guarded.fresh_leaf_ranges().count(), 2);
        assert!(matches!(guarded.capture_fresh_leaves(&pool), Err(PoolRuntimeError::CorruptRoot(_))));
        assert!(volume.dirty_ranges.is_empty());
        assert_eq!(pool.pending_payload.total(), 0);
        assert_eq!(pool.pool().raw_member_next_records(), frontier);
        assert_eq!(pool.dataset_root(id).unwrap(), root);
        assert_eq!(volume.read_blocks(&pool, start, 1).unwrap(), old[..BLOCK]);
    }

    #[test]
    fn planned_deep_edits_capture_both_paths_at_every_split() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let level = PreparedMemberNodeWalk::MAX_PATH_LEVEL;
        for split in 2..=level {
            let capacity = ((1_u64 << (level * 8)) + 1) * u64::from(BLOCKS) * BLOCK as u64;
            let id = DatasetId::from_bytes([split; 16]);
            let name = format!("split-{split}");
            pool.create_volume(&name, id, capacity, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
            let mut volume = pool.open_volume_export(&name).unwrap();
            let boundary = 1_u64 << (split * 8);
            let start = boundary * u64::from(BLOCKS) - 1;
            volume.write_blocks(&pool, start, &[1; 2 * BLOCK]).unwrap();
            volume.flush(&mut pool).unwrap();
            let write = ClassifiedVolumeWrite::classify(&[2; 2 * BLOCK]);
            let pair = volume.plan_local_write(start, write);
            let LocalVolumeLeafAdmission::Pinned(pinned) = pair.pin_fresh_leaves(&pool).unwrap()
            else { panic!("expected a pinned local path at split {split}"); };
            let read = pinned.read();
            let path = read.singleton_path();
            assert_eq!(path.branches.iter().flatten().count(), usize::from(level + split));
            assert!(path.leaves.iter().all(|leaf| leaf.as_ref().unwrap().birth.is_some()));
            assert!(!read.finish(&pool).unwrap().can_capture_fresh_leaves());
        }
    }

    #[test]
    fn planned_mounted_first_write_reuses_empty_leaf_without_bypassing_admission() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 7);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let start = u64::from(BLOCKS) - 1;
        let bytes = [[3; BLOCK], [4; BLOCK]].concat();
        let vacant = volume.plan_local_zero(start, 2);
        assert_eq!(vacant.planned.as_ref().map(Vec::len), Some(2));
        vacant.write_releasing_owner(&pool, |guard| *guard).unwrap();
        assert!(volume.dirty_ranges.is_empty());
        assert_eq!(pool.pending_payload.total(), 0);

        let other_dir = tempfile::tempdir().unwrap();
        let other = runtime(other_dir.path());
        let plan = volume.plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes));
        assert_eq!(plan.planned.as_ref().map(Vec::len), Some(2));
        assert!(matches!(plan.write_releasing_owner(&other, |guard| *guard),
            Err(PoolRuntimeError::StaleVolumeHandle(_))));
        assert_eq!(other.pending_payload.total(), 0);
        assert!(volume.dirty_ranges.is_empty());
        volume
            .plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes))
            .write_releasing_owner(&pool, |guard| *guard)
            .unwrap();
        assert_eq!(volume.read_blocks(&pool, start, 2).unwrap(), bytes);
        volume.flush(&mut pool).unwrap();
        assert!(volume
            .plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes))
            .planned
            .is_none());
        drop(volume);
        let pool = reopen(pool);
        assert_eq!(pool.open_volume("vol").unwrap().read_blocks(&pool, start, 2).unwrap(), bytes);
    }

    #[test]
    fn planned_mounted_write_can_reuse_a_dirty_suffix_after_a_fresh_leaf() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        volume.write_blocks(&pool, boundary - 1, &[1; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, boundary, &[2; BLOCK]).unwrap();
        let bytes = [[3; BLOCK], [4; BLOCK]].concat();
        let mixed = volume.plan_local_write(boundary - 1, ClassifiedVolumeWrite::classify(&bytes));
        let leaves = mixed.planned.as_ref().unwrap();
        assert_eq!(leaves.len(), 1);
        assert_eq!(leaves[0].0, 1);
        let captured = mixed.capture_fresh_leaves(&pool).unwrap();
        assert_eq!(captured.leaves.len(), 1);
        assert_eq!(captured.leaves[0].0.index, 0);
        captured.prepare().unwrap().write_releasing_owner(&pool, |guard| *guard).unwrap();
        assert_eq!(volume.read_blocks(&pool, boundary - 1, 2).unwrap(), bytes);
        volume.flush(&mut pool).unwrap();
        drop(volume);
        let pool = reopen(pool);
        assert_eq!(pool.open_volume("vol").unwrap().read_blocks(&pool, boundary - 1, 2).unwrap(), bytes);
    }

    #[test]
    fn planned_mounted_committed_pair_refusal_keeps_both_leaves_and_claims() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "alpha", 31);
        create_volume(&mut pool, "beta", 32);
        let start = u64::from(BLOCKS) - 1;
        let mut seed = pool.open_volume("beta").unwrap();
        let before = [[1; BLOCK], [2; BLOCK], [3; BLOCK], [4; BLOCK]].concat();
        seed.write_blocks(&pool, start - 1, &before).unwrap();
        seed.flush(&mut pool).unwrap();
        let mut sibling = pool.open_volume_export("alpha").unwrap();
        sibling.write_blocks(&pool, 0, &[5; BLOCK]).unwrap();
        let claim = pool.pending_payload.total();
        let free = pool.pool().pool_stats().available_bytes;
        let mut volume = pool.open_volume_export("beta").unwrap();
        let bytes = [[0; BLOCK], [6; BLOCK]].concat();
        let captured = volume
            .plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes))
            .capture_fresh_leaves(&pool)
            .unwrap();
        assert_eq!(captured.leaves.len(), 2);
        assert!(captured.leaves.iter().all(|(_, bytes)| bytes.is_some()));
        let prepared = captured.prepare().unwrap();
        pool.pool_mut().set_low_watermark_bytes(free - claim);
        assert!(matches!(prepared.write_releasing_owner(&pool, |guard| *guard),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })));
        assert_eq!(pool.pending_payload.total(), claim);
        assert_eq!(volume.claim.reserved_bytes(), 0);
        assert_eq!(volume.read_blocks(&pool, start - 1, 4).unwrap(), before);

        pool.pool_mut().set_low_watermark_bytes(0);
        volume
            .plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes))
            .capture_fresh_leaves(&pool)
            .unwrap()
            .prepare()
            .unwrap()
            .write_releasing_owner(&pool, |guard| *guard)
            .unwrap();
        volume.flush(&mut pool).unwrap();
        assert_eq!(pool.pending_payload.total(), claim);
        drop((sibling, volume));
        let pool = reopen(pool);
        let expected = [[1; BLOCK], [0; BLOCK], [6; BLOCK], [4; BLOCK]].concat();
        assert_eq!(pool.open_volume("beta").unwrap().read_blocks(&pool, start - 1, 4).unwrap(), expected);
    }

    #[test]
    fn planned_mounted_zero_authenticates_the_fresh_half_and_keeps_adjacent_data() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let start = u64::from(BLOCKS) - 33;
        let old = vec![1; 66 * BLOCK];
        volume.write_blocks(&pool, start, &old).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, start + 33, &[5; BLOCK]).unwrap();

        let oversized = volume.plan_local_zero(start + 1, 65);
        assert!(oversized.planned.is_none());
        assert!(!oversized.can_capture_fresh_leaves());
        let plan = volume.plan_local_zero(start + 1, 64);
        assert_eq!(plan.planned.as_ref().map(Vec::len), Some(1));
        assert_eq!(plan.planned.as_ref().unwrap()[0].0, 1);
        let captured = plan.capture_fresh_leaves(&pool).unwrap();
        assert_eq!(captured.leaves.len(), 1);
        assert_eq!(captured.leaves[0].0.index, 0);
        captured.prepare().unwrap().write_releasing_owner(&pool, |guard| *guard).unwrap();
        let mut expected = old;
        expected[BLOCK..65 * BLOCK].fill(0);
        assert_eq!(volume.read_blocks(&pool, start, 66).unwrap(), expected);
        assert_eq!(volume.dirty_ranges.len(), 2);
        volume.flush(&mut pool).unwrap();
        drop(volume);
        let pool = reopen(pool);
        assert_eq!(pool.open_volume("vol").unwrap().read_blocks(&pool, start, 66).unwrap(), expected);
    }

    #[test]
    fn planned_mounted_committed_zero_pair_leaves_holes_unstaged() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let edge = u64::from(BLOCKS);
        volume.write_blocks(&pool, edge - 2, &[1; BLOCK]).unwrap();
        volume.write_blocks(&pool, edge + 1, &[2; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();

        let capture = volume
            .plan_local_zero(edge - 1, 3)
            .capture_fresh_leaves(&pool)
            .unwrap();
        assert_eq!(capture.leaves.len(), 2);
        capture.prepare().unwrap().write_releasing_owner(&pool, |guard| *guard).unwrap();
        assert_eq!(volume.dirty_ranges.len(), 1);
        assert_eq!(volume.dirty_ranges[&1].edits.len(), 1);
        assert!(matches!(volume.dirty_ranges[&1].edits.get(&1), Some(None)));
        volume.flush(&mut pool).unwrap();
        drop(volume);
        let pool = reopen(pool);
        let expected = [[1; BLOCK], [0; BLOCK], [0; BLOCK], [0; BLOCK]].concat();
        assert_eq!(pool.open_volume("vol").unwrap().read_blocks(&pool, edge - 2, 4).unwrap(), expected);
    }

    #[test]
    fn planned_mounted_pair_keeps_both_edits_and_sibling_credit_on_refusal() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "alpha", 31);
        create_volume(&mut pool, "beta", 32);
        let mut sibling = pool.open_volume_export("alpha").unwrap();
        let mut volume = pool.open_volume_export("beta").unwrap();
        let boundary = u64::from(BLOCKS);
        sibling.write_blocks(&pool, 0, &[1; BLOCK]).unwrap();
        volume.write_blocks(&pool, boundary - 1, &[[2; BLOCK], [3; BLOCK]].concat()).unwrap();
        let prior = pool.pending_payload.total();
        let own = volume.claim.reserved_bytes();
        let free = pool.pool().pool_stats().available_bytes;
        let start = boundary - 32;
        let bytes = [[4; 32 * BLOCK], [5; 32 * BLOCK]].concat();
        let planned = volume.plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes));
        assert_eq!(planned.planned.as_ref().map(Vec::len), Some(2));
        // Make credit unavailable after planning, before taking the owner.
        pool.pool_mut().set_low_watermark_bytes(free - prior);
        assert!(matches!(planned.write_releasing_owner(&pool, |guard| *guard),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })));
        assert_eq!(pool.pending_payload.total(), prior);
        assert_eq!(volume.claim.reserved_bytes(), own);
        assert_eq!(volume.read_blocks(&pool, boundary - 2, 4).unwrap(),
            [[0; BLOCK], [2; BLOCK], [3; BLOCK], [0; BLOCK]].concat());

        pool.pool_mut().set_low_watermark_bytes(0);
        volume
            .plan_local_write(start, ClassifiedVolumeWrite::classify(&bytes))
            .write_releasing_owner(&pool, |guard| *guard)
            .unwrap();
        assert_eq!(volume.read_blocks(&pool, start, 64).unwrap(), bytes);
        volume.flush(&mut pool).unwrap();
        assert_eq!(pool.pending_payload.total(), sibling.claim.reserved_bytes());
        drop((sibling, volume));
        let pool = reopen(pool);
        assert_eq!(pool.open_volume("beta").unwrap().read_blocks(&pool, start, 64).unwrap(), bytes);
    }

    #[test]
    fn shared_dirty_window_conserves_growth_while_the_pool_owner_is_released() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let mut sibling = pool.dirty_window();
        let one = BLOCK as u64;
        let cap = pool.dirty_limit();
        assert!(sibling.try_grow_to(cap - one));
        volume.write_blocks(&pool, 1, &[1; BLOCK]).unwrap();
        assert_eq!(pool.dirty_bytes(), cap);
        assert!(volume.pressure_writeback_due());
        let physical = volume.claim.reserved_bytes();
        // Insert before cancel: the final cost is unchanged but passing
        // through two occupied slots requires spare credit.
        let mut data = [0; 2 * BLOCK];
        data[..BLOCK].fill(2);
        assert!(matches!(volume.write_blocks(&pool, 0, &data), Err(PoolRuntimeError::DirtyWindowFull)));
        assert_eq!(volume.claim.reserved_bytes(), physical);
        assert_eq!(volume.read_blocks(&pool, 0, 2).unwrap(), [[0; BLOCK], [1; BLOCK]].concat());
        volume.write_blocks(&pool, 1, &[3; BLOCK]).unwrap();
        assert_eq!(pool.dirty_bytes(), cap);
        // The guard's destructor runs precisely between admission and the
        // private copy. A sibling must not see the cancellation early.
        struct Guard<'a>(&'a PoolRuntime, &'a mut DirtyWindow);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                assert!(!self.1.try_grow_to(self.1.bytes() + 1));
                self.1.release_to(self.1.bytes() - 1);
            }
        }
        volume.plan_local_zero(1, 1).write_releasing_owner(Guard(&pool, &mut sibling), |guard| guard.0).unwrap();
        assert_eq!(pool.dirty_bytes(), cap - one - 1);
        assert_eq!(volume.claim.reserved_bytes(), 0);
        assert!(!volume.pressure_writeback_due());
        volume.write_blocks(&pool, 0, &[4; BLOCK]).unwrap();
        assert_eq!(pool.dirty_bytes(), cap - 1);
        assert!(sibling.try_grow_to(cap - one));
        assert!(!sibling.try_grow_to(u64::MAX));
        drop(volume);
        assert_eq!(pool.dirty_bytes(), cap - one);
        drop(sibling);
        assert_eq!(pool.dirty_bytes(), 0);
        assert_eq!(pool.open_volume("vol").unwrap().read_blocks(&pool, 0, 2).unwrap(), [0; 2 * BLOCK]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn shared_dirty_window_is_fixed_by_import_not_by_each_attached_writer() {
        let dir = tempfile::tempdir().unwrap();
        let pool = runtime(dir.path());
        let mut first = pool.dirty_window();
        assert!(pool.set_import_dirty_limit(Some(0)).is_err());
        assert!(pool.set_import_dirty_limit(Some(257)).is_err());
        pool.set_import_dirty_limit(Some(4)).unwrap();
        let mut second = pool.dirty_window();
        assert!(first.try_grow_to(2 << 20));
        assert!(!first.writeback_due());
        assert!(second.try_grow_to(1 << 20));
        assert!(first.writeback_due() && second.writeback_due());
        assert!(pool.set_import_dirty_limit(None).is_err());
        assert!(!first.try_grow_to((3 << 20) + 1));
        assert_eq!(pool.dirty_bytes(), 3 << 20);
        drop(first);
        assert!(!second.writeback_due());
        assert!(second.try_grow_to(4 << 20));
        let other = tempfile::tempdir().unwrap();
        let peer = runtime(other.path());
        assert_eq!(peer.dirty_limit(), MAX_DIRTY_BYTES);
        assert_eq!(peer.dirty_bytes(), 0);
    }

    #[test]
    fn planned_mounted_zero_keeps_tombstones_but_releases_a_canceled_dirty_leaf() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        volume.write_blocks(&pool, boundary - 1, &[1; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, boundary - 1, &[[2; BLOCK], [3; BLOCK]].concat()).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let other = runtime(dir.path());
        let prior = volume.claim.reserved_bytes();
        let plan = volume.plan_local_zero(boundary - 1, 2);
        assert_eq!(plan.planned.as_ref().map(Vec::len), Some(2));
        assert!(matches!(plan.write_releasing_owner(&other, |guard| *guard),
            Err(PoolRuntimeError::StaleVolumeHandle(_))));
        assert_eq!(pool.pending_payload.total(), prior);
        assert_eq!(other.pending_payload.total(), 0);
        assert_eq!(volume.read_blocks(&pool, boundary - 1, 2).unwrap(), [[2; BLOCK], [3; BLOCK]].concat());

        volume
            .plan_local_zero(boundary - 1, 2)
            .write_releasing_owner(&pool, |guard| *guard)
            .unwrap();
        assert_eq!(volume.dirty_ranges.len(), 1);
        assert!(matches!(volume.dirty_ranges[&0].edits.get(&(BLOCKS - 1)), Some(None)));
        assert_eq!(pool.dirty_bytes(), (BLOCK + std::mem::size_of::<volume_ranges::Span>()) as u64);
        assert_eq!(other.dirty_bytes(), 0);
        assert!(pool.pending_payload.total() < prior);
        assert_eq!(volume.read_blocks(&pool, boundary - 1, 2).unwrap(), [0; 2 * BLOCK]);
        volume.flush(&mut pool).unwrap();
        assert_eq!(pool.pending_payload.total(), 0);
        drop(volume);
        let pool = reopen(pool);
        assert_eq!(pool.open_volume("vol").unwrap().read_blocks(&pool, boundary - 1, 2).unwrap(), [0; 2 * BLOCK]);
    }

    #[test]
    fn planned_standalone_full_zero_keeps_only_the_requested_mappings() {
        use volume_ranges::{BLOCK, BLOCKS};
        let boundary = u64::from(BLOCKS);
        for preserve in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut pool = runtime(dir.path());
            create_volume(&mut pool, "vol", 5);
            let mut volume = pool.open_volume_export("vol").unwrap();
            let start = boundary - 1;
            volume.write_blocks(&pool, start, &[1; BLOCK]).unwrap();
            volume.write_blocks(&pool, boundary + 1, &[2; BLOCK]).unwrap();
            volume.flush(&mut pool).unwrap();
            assert!(!volume.plan_local_zero(start, boundary).can_capture_fresh_leaves());
            assert!(!volume.plan_local_zero_mapped(start, boundary).can_capture_fresh_leaves());
            assert!(!volume.plan_bounded_local_zero(start, boundary + 1, preserve).can_capture_fresh_leaves());
            let LocalVolumeLeafAdmission::Pinned(pinned) = volume
                .plan_bounded_local_zero(start, boundary, preserve).pin_fresh_leaves(&pool).unwrap()
            else { panic!("expected a bounded two-leaf zero"); };
            pinned.read().finish(&pool).unwrap().stage_under_owner(&pool).unwrap();
            volume.flush(&mut pool).unwrap();
            drop(volume);
            let pool = reopen(pool);
            let volume = pool.open_volume("vol").unwrap();
            let leaf = |index| decode_fresh_volume_leaf(volume.load_fresh_leaf_bytes(pool.pool(), index).unwrap()).unwrap();
            assert_eq!(leaf(0).contains_base(BLOCKS - 1), preserve);
            assert_eq!(leaf(1).contains_base(1), preserve);
            assert!(!leaf(1).contains_base(0));
            assert_eq!(volume.read_blocks(&pool, start, boundary).unwrap(), vec![0; BLOCKS as usize * BLOCK]);
        }
    }

    #[test]
    fn no_unmap_zeroout_respects_staged_edits_and_fresh_mappings() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        let seed = [[1; BLOCK], [2; BLOCK], [3; BLOCK]].concat();
        volume.write_blocks(&pool, boundary - 2, &seed).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.zero_blocks(&pool, boundary - 1, 1).unwrap();
        volume.write_blocks(&pool, boundary - 3, &[4; BLOCK]).unwrap();
        let plan = volume.plan_local_zero_mapped(boundary - 3, 5);
        let plan = plan.capture_fresh_leaves(&pool).unwrap().prepare().unwrap();
        plan.write_releasing_owner(&pool, |guard| *guard).unwrap();
        assert_eq!(volume.read_blocks(&pool, boundary - 3, 5).unwrap(), [0; 5 * BLOCK]);
        volume.flush(&mut pool).unwrap();
        drop(volume);
        let pool = reopen(pool);
        let volume = pool.open_volume("vol").unwrap();
        let leaf = |index| {
            decode_fresh_volume_leaf(volume.load_fresh_leaf_bytes(pool.pool(), index).unwrap()).unwrap()
        };
        let a = leaf(0);
        let b = leaf(1);
        assert!(a.contains_base(BLOCKS - 3));
        assert!(a.contains_base(BLOCKS - 2));
        assert!(!a.contains_base(BLOCKS - 1));
        assert!(b.contains_base(0));
        assert!(!b.contains_base(1));
        assert_eq!(volume.read_blocks(&pool, boundary - 3, 5).unwrap(), [0; 5 * BLOCK]);
    }

    #[test]
    fn pool_capacity_refusal_is_typed_and_preserves_root_and_usage() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let volume_id = create_volume(&mut owner, "vol", 62);
        let root_before = owner.dataset_root(volume_id).unwrap();
        let capacity_before = owner.physical_capacity().unwrap();
        owner.pool_mut().set_low_watermark_bytes(u64::MAX);
        owner.ensure_physical_capacity(0).unwrap();

        let mut volume = owner.open_volume("vol").unwrap();
        assert!(matches!(
            volume.write_blocks(&owner, 0, &[0x6b; 4096]),
            Err(PoolRuntimeError::PhysicalNoSpace {
                requested_bytes: 4096,
                ..
            })
        ));

        assert_eq!(owner.dataset_root(volume_id).unwrap(), root_before);
        assert_eq!(owner.physical_capacity().unwrap(), capacity_before);
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), vec![0; 4096]);
    }

    #[test]
    fn volume_export_pin_refuses_lifecycle_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let volume_id = create_volume(&mut owner, "vol", 63);
        owner.create_volume_snapshot("vol@snap").unwrap();
        let clone = owner.create_volume_clone("clone", "vol@snap").unwrap();

        let exported = owner.open_volume_export("vol").unwrap();
        assert!(matches!(
            owner.open_volume_export("vol"),
            Err(PoolRuntimeError::VolumeAlreadyExported(id)) if id == volume_id
        ));
        let root_before = owner.dataset_root(volume_id).unwrap();
        let capacity_before = owner.physical_capacity().unwrap();
        let reclaim_before = owner.pending_volume_reclaim_objects();

        let mut competing = owner.open_volume("vol").unwrap();
        competing.write_blocks(&owner, 0, &[7; 4096]).unwrap();
        let capacity_with_claim = owner.physical_capacity().unwrap();
        assert!(capacity_with_claim.available_bytes < capacity_before.available_bytes);
        assert_eq!(capacity_with_claim.used_bytes, capacity_before.used_bytes);
        assert!(matches!(
            competing.flush(&mut owner),
            Err(PoolRuntimeError::VolumeExportActive { dataset_id, .. })
                if dataset_id == volume_id
        ));

        for result in [
            owner.resize_volume("vol", 8 * 1024 * 1024).map(|_| ()),
            owner.create_volume_snapshot("vol@blocked").map(|_| ()),
            owner.restore_volume_snapshot("vol@snap").map(|_| ()),
            owner.rename_dataset("vol", "renamed").map(|_| ()),
            owner.destroy_volume("vol").map(|_| ()),
        ] {
            assert!(matches!(
                result,
                Err(PoolRuntimeError::VolumeExportActive { dataset_id, .. })
                    if dataset_id == volume_id
            ));
        }
        assert_eq!(owner.dataset_root(volume_id).unwrap(), root_before);
        // A refused publish and refused admin operations neither consume the
        // held space nor return it while the writer still owns dirty data.
        assert_eq!(owner.physical_capacity().unwrap(), capacity_with_claim);
        drop(competing);
        assert_eq!(owner.physical_capacity().unwrap(), capacity_before);
        assert_eq!(owner.pending_volume_reclaim_objects(), reclaim_before);
        assert!(owner.dataset_catalog().contains("vol"));
        assert!(!owner.dataset_catalog().contains("renamed"));
        assert!(!owner.dataset_catalog().contains("vol@blocked"));

        let clone_export = owner.open_volume_export("clone").unwrap();
        assert!(matches!(
            owner.promote_volume_clone("clone"),
            Err(PoolRuntimeError::VolumeExportActive { dataset_id, .. })
                if dataset_id == clone.clone_id
        ));
        assert!(matches!(
            owner.destroy_volume_clone("clone"),
            Err(PoolRuntimeError::VolumeExportActive { dataset_id, .. })
                if dataset_id == clone.clone_id
        ));
        drop(clone_export);
        owner.promote_volume_clone("clone").unwrap();

        drop(exported);
        owner.resize_volume("vol", 8 * 1024 * 1024).unwrap();
        let reopened_export = owner.open_volume_export("vol").unwrap();
        drop(reopened_export);
    }

    #[test]
    fn volume_export_pin_is_process_local_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 64);
        let predecessor = owner.open_volume_export("vol").unwrap();
        let config = owner.pool().config().clone();
        drop(owner);

        let pool = Pool::open(config, PoolProperties::default(), &StoreOptions::default()).unwrap();
        let reopened = PoolRuntime::open(pool).unwrap();
        let successor = reopened.open_volume_export("vol").unwrap();
        assert_eq!(
            successor.read_blocks(&reopened, 0, 1).unwrap(),
            vec![0; 4096]
        );
        assert!(matches!(
            predecessor.read_blocks(&reopened, 0, 1),
            Err(PoolRuntimeError::StaleVolumeHandle(_))
        ));

        drop(predecessor);
        drop(successor);
    }

    fn reopen(runtime: PoolRuntime) -> PoolRuntime {
        let config = runtime.pool().config().clone();
        drop(runtime);
        let pool = Pool::open(config, PoolProperties::default(), &StoreOptions::default()).unwrap();
        PoolRuntime::open(pool).unwrap()
    }

    fn publish_volume_destroy_with_pending_reclaim(
        owner: &mut PoolRuntime,
        path: &str,
    ) -> Vec<ObjectKey> {
        let volume = owner.open_volume(path).unwrap();
        let released_reference = owner.root.dataset_roots.get(&volume.dataset_id).unwrap();
        let mut next = owner.root.clone();
        next.catalog.edit().destroy(path).unwrap();
        next.dataset_roots.remove(&volume.dataset_id);
        next.generation = next_generation(next.generation).unwrap();
        let candidates = volume_reclaim_candidates(&owner.pool, released_reference, &next).unwrap();
        assert_eq!(
            owner
                .publish_volume_release(released_reference, next)
                .unwrap(),
            candidates.len() as u64,
        );
        candidates
    }

    #[test]
    fn external_mutation_deadline_fences_volume_mutation_and_flush() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 77);
        let deadline =
            ExternalMutationDeadline::new_until(Instant::now() + Duration::from_secs(60));
        owner
            .install_external_mutation_deadline(deadline.clone())
            .unwrap();

        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x4d; 4096]).unwrap();
        deadline.fence();
        assert!(!deadline.renew_until(Instant::now() + Duration::from_secs(60)));
        assert!(!deadline.is_live());

        assert!(matches!(
            volume.write_blocks(&owner, 1, &[0x4e; 4096]),
            Err(PoolRuntimeError::ExternalMutationAuthorityExpired {
                operation: "volume write"
            })
        ));
        assert!(matches!(
            volume.flush(&mut owner),
            Err(PoolRuntimeError::ExternalMutationAuthorityExpired {
                operation: "volume flush"
            })
        ));

        drop(volume);
        let reopened = reopen(owner);
        let volume = reopened.open_volume("vol").unwrap();
        assert_eq!(
            volume.read_blocks(&reopened, 0, 1).unwrap(),
            vec![0; 4096],
            "staged predecessor bytes must not become durable after fencing"
        );
    }

    #[test]
    fn pool_root_refuses_checksum_corruption() {
        let root = CanonicalPoolRoot {
            generation: 1,
            encoded_selection: None,
            checked_predecessor: None,
            catalog: RootCatalog::new(DatasetCatalog::new()),
            pool_properties: RootProperties::new(PropertySet::new()),
            dataset_roots: selected_rows::RootRows::default(),
            file_reservations: FileReservations::default(),
            filesystem_reclaim_indexes: BTreeMap::new().into(),
            volume_reclaim_cursors: Arc::default(),
            pack_directory: None,
            replicated_volume: None,
            member_next_records: BTreeMap::new(),
        };
        let mut bytes = encode_pool_root(&root);
        bytes[10] ^= 0x80;
        assert!(matches!(
            decode_pool_root(&bytes),
            Err(PoolRuntimeError::CorruptRoot("Pool-root checksum mismatch"))
        ));
    }

    #[test]
    fn pool_root_binds_member_frontier_and_refuses_unrecoverable_records() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 7);
        assert_eq!(owner.root.member_next_records.len(), 1);
        let expected = owner.root.member_next_records.clone();
        let owner = reopen(owner);
        assert_eq!(owner.root.member_next_records, expected);
        let mut invalid = owner.root.clone();
        *invalid.member_next_records.values_mut().next().unwrap() = u64::MAX;
        let mut pool = owner.pool;
        pool.put(
            DeviceIoClass::Data,
            canonical_pool_root_key(),
            &encode_pool_root(&invalid),
        )
        .unwrap();
        pool.sync_all().unwrap();
        let config = pool.config().clone();
        drop(pool);
        let pool = Pool::open(config, PoolProperties::default(), &StoreOptions::default()).unwrap();
        assert!(matches!(
            PoolRuntime::open(pool),
            Err(PoolRuntimeError::Store(StoreError::InvalidOptions {
                reason: "committed Pool root requires a later raw member record frontier"
            }))
        ));
    }

    #[test]
    fn filesystem_destroy_atomically_removes_catalog_and_typed_root() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner
            .create_dataset_with_root(
                "root",
                ROOT_DATASET_ID,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"root-filesystem",
            )
            .unwrap();
        let named_id = DatasetId::from_bytes([0x45; 16]);
        owner
            .create_dataset_with_root(
                "named",
                named_id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"named-filesystem",
            )
            .unwrap();

        assert_eq!(owner.destroy_filesystem("named").unwrap(), named_id);
        assert!(!owner.dataset_catalog().contains("named"));
        assert!(owner.dataset_root(named_id).is_none());
        assert_eq!(
            owner
                .load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem)
                .unwrap(),
            b"root-filesystem",
        );

        let owner = reopen(owner);
        assert!(!owner.dataset_catalog().contains("named"));
        assert!(owner.dataset_root(named_id).is_none());
        assert_eq!(
            owner
                .load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem)
                .unwrap(),
            b"root-filesystem",
        );
    }

    #[test]
    fn property_edit_preserves_pending_transaction_and_checks_actual_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 1);
        let selected = owner.committed_dataset_catalog();
        let before = selected.snapshot().unwrap();
        owner.dataset_catalog_mut().unwrap().rename("vol", "moved").unwrap();
        let props = PropertySet::from_key_value_blob(b"access.readonly=on\n");
        assert!(matches!(
            owner.replace_dataset_properties("vol", &props),
            Err(PoolRuntimeError::UnsupportedDatasetProperties(_))
        ));
        assert!(Arc::ptr_eq(&before, &selected.snapshot().unwrap()));
        assert_eq!(owner.dataset_catalog().lookup("moved"), Ok(id));
        owner.publish_metadata().unwrap();
        let generation = owner.generation();
        let mut forged = DatasetCatalog::new();
        forged.create(
            "different", id, DatasetType::Volume, generation, b"layout.placement\n".to_vec(),
            DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        *owner.dataset_catalog_mut().unwrap() = forged;
        assert!(matches!(
            owner.publish_metadata(),
            Err(PoolRuntimeError::UnsupportedDatasetProperties(_))
        ));
        assert_eq!(owner.generation(), generation);
        assert_eq!(selected.snapshot().unwrap().lookup("moved"), Ok(id));
        assert_eq!(owner.dataset_catalog().lookup("different"), Ok(id));
        owner.discard_metadata_candidate();
        owner.replace_dataset_properties("moved", &props).unwrap();
        let owner = reopen(owner);
        let reopened = owner.dataset_catalog().get_properties("moved").unwrap();
        assert_eq!(reopened.to_key_value_blob(), props.to_key_value_blob());
    }

    #[test]
    fn catalog_view_advances_only_when_metadata_is_published() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "before", 16);
        let view = owner.committed_dataset_catalog();
        let before = view.snapshot().unwrap();
        owner.publish_metadata().unwrap();
        assert!(Arc::ptr_eq(&before, &view.snapshot().unwrap()));

        owner.dataset_catalog_mut().unwrap().rename("before", "after").unwrap();
        assert_eq!(owner.dataset_catalog().lookup("after").unwrap(), id);
        assert!(Arc::ptr_eq(&before, &view.snapshot().unwrap()));
        assert!(!before.contains("after"));
        owner.publish_metadata().unwrap();
        let after = view.snapshot().unwrap();
        assert_eq!(after.lookup("after").unwrap(), id);
        assert!(!after.contains("before"));
        assert_eq!(before.lookup("before").unwrap(), id);
    }

    #[test]
    fn filesystem_destroy_refuses_children_and_snapshot_lineage() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let parent_id = DatasetId::from_bytes([0x51; 16]);
        let child_id = DatasetId::from_bytes([0x52; 16]);
        owner
            .create_dataset_with_root(
                "parent",
                parent_id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"parent-filesystem",
            )
            .unwrap();
        owner
            .create_dataset_with_root(
                "parent/child",
                child_id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"child-filesystem",
            )
            .unwrap();

        assert!(matches!(
            owner.destroy_filesystem("parent"),
            Err(PoolRuntimeError::InvalidFilesystem(
                "filesystem has child datasets; destroy them first"
            ))
        ));
        assert!(owner.dataset_root(parent_id).is_some());
        owner.destroy_filesystem("parent/child").unwrap();

        let source_reference = owner.dataset_root(parent_id).unwrap();
        let snapshot_id = DatasetId::from_bytes([0x53; 16]);
        let snapshot = SnapshotRoot::new(2, source_reference).unwrap();
        owner
            .create_dataset_with_root(
                "parent@before",
                snapshot_id,
                DatasetType::Snapshot,
                Vec::new(),
                DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS),
                SyncGuarantee::Local,
                snapshot.snapshot_generation,
                &snapshot.encode(),
            )
            .unwrap();
        owner
            .dataset_catalog_mut()
            .unwrap()
            .set_lineage_parent("parent@before", parent_id)
            .unwrap();
        owner.publish_metadata().unwrap();

        assert!(matches!(
            owner.destroy_filesystem("parent"),
            Err(PoolRuntimeError::InvalidFilesystem(
                "filesystem has snapshots; destroy them first"
            ))
        ));
        assert!(owner.dataset_root(parent_id).is_some());
        assert!(owner.dataset_root(snapshot_id).is_some());
    }

    #[test]
    fn receipt_digest_does_not_replace_the_immutable_reference_digest() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let key = ObjectKey::from_name(b"independent immutable reference");
        let current = b"bytes validated by placement";
        owner.pool.put(DeviceIoClass::Data, key, current).unwrap();

        assert_eq!(
            load_immutable_ref(
                &owner.pool,
                ImmutableObjectRef {
                    object_key: key,
                    digest: *blake3::hash(current).as_bytes(),
                },
            )
            .unwrap(),
            current,
        );
        assert!(matches!(
            load_immutable_ref(
                &owner.pool,
                ImmutableObjectRef {
                    object_key: key,
                    digest: *blake3::hash(b"bytes from a different reference").as_bytes(),
                },
            ),
            Err(PoolRuntimeError::CorruptRoot(
                "referenced immutable-object digest differs"
            ))
        ));
    }

    #[test]
    fn direct_create_refuses_unbound_placement_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "held", 1);
        let mut held = owner.open_volume("held").unwrap();
        held.write_blocks(&owner, 0, &[0x5a; 4096]).unwrap();
        let generation = owner.generation();
        let capacity = owner.physical_capacity().unwrap();
        let id = DatasetId::from_bytes([2; 16]);
        let fields = b"layout.placement\r\nlayout.placement=replicated=2";
        for kind in [DatasetType::Filesystem, DatasetType::Volume] {
            let result = owner.create_dataset_with_root(
                "new",
                id,
                kind,
                fields.to_vec(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"unpublished",
            );
            assert!(matches!(
                result,
                Err(PoolRuntimeError::UnsupportedDatasetProperties(_))
            ));
            assert_eq!(owner.generation(), generation);
            assert_eq!(owner.physical_capacity().unwrap(), capacity);
            assert!(owner.dataset_root(id).is_none());
            assert!(!owner.dataset_catalog().contains("new"));
        }
        held.flush(&mut owner).unwrap();
        assert_eq!(create_volume(&mut owner, "new", 2), id);
        let owner = reopen(owner);
        let held = owner.open_volume("held").unwrap();
        assert_eq!(held.read_blocks(&owner, 0, 1).unwrap(), vec![0x5a; 4096]);
        assert_eq!(owner.open_volume("new").unwrap().dataset_id(), id);
    }

    #[test]
    fn named_volumes_share_one_owner_without_aliasing() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let first_id = create_volume(&mut owner, "first", 1);
        let second_id = create_volume(&mut owner, "second", 2);
        let digest = [9_u8; 32];
        assert_ne!(
            volume_chunk_key(first_id, 0, 2, 0, digest),
            volume_chunk_key(second_id, 0, 2, 0, digest)
        );

        let mut first = owner.open_volume("first").unwrap();
        let mut second = owner.open_volume("second").unwrap();
        first.write_blocks(&owner, 0, &vec![0x5a; 4096]).unwrap();
        second.write_blocks(&owner, 0, &vec![0xa5; 4096]).unwrap();
        first.flush(&mut owner).unwrap();
        second.flush(&mut owner).unwrap();

        let owner = reopen(owner);
        let first = owner.open_volume("first").unwrap();
        let second = owner.open_volume("second").unwrap();
        assert_eq!(first.read_blocks(&owner, 0, 1).unwrap(), vec![0x5a; 4096]);
        assert_eq!(second.read_blocks(&owner, 0, 1).unwrap(), vec![0xa5; 4096]);
        assert_eq!(first.read_blocks(&owner, 1, 1).unwrap(), vec![0; 4096]);
    }

    #[test]
    fn unflushed_overwrite_cannot_change_committed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 3);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![1; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        volume.write_blocks(&owner, 0, &vec![2; 4096]).unwrap();
        drop(volume);

        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), vec![1; 4096]);
    }

    #[test]
    fn volume_bounds_zero_and_reopen_are_exact() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 4);
        let mut volume = owner.open_volume("vol").unwrap();
        assert!(matches!(
            volume.read_blocks(&owner, volume.geometry().block_count(), 1),
            Err(PoolRuntimeError::Bounds)
        ));
        volume.write_blocks(&owner, 2, &vec![7; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        volume.zero_blocks(&owner, 2, 1).unwrap();
        volume.flush(&mut owner).unwrap();

        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 2, 1).unwrap(), vec![0; 4096]);
    }

    #[test]
    fn volume_resize_refuses_mapped_tail_then_shrinks_an_unmapped_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 8);
        let mut volume = owner.open_volume("vol").unwrap();
        let blocks_per_chunk = VOLUME_CHUNK_SIZE / 4096;
        volume.write_blocks(&owner, 0, &vec![0x11; 4096]).unwrap();
        volume
            .write_blocks(&owner, blocks_per_chunk as u64 + 4, &vec![0x22; 4096])
            .unwrap();
        volume
            .write_blocks(&owner, 2 * blocks_per_chunk as u64, &vec![0x33; 4096])
            .unwrap();
        volume.flush(&mut owner).unwrap();

        let shrink_bytes = VOLUME_CHUNK_SIZE as u64 + 4096;
        assert!(owner.resize_volume("vol", shrink_bytes).is_err());
        volume.zero_blocks(&owner, blocks_per_chunk as u64 + 4, 1).unwrap();
        volume.zero_blocks(&owner, 2 * blocks_per_chunk as u64, 1).unwrap();
        volume.flush(&mut owner).unwrap();
        let result = owner.resize_volume("vol", shrink_bytes).unwrap();
        assert_eq!(result.geometry.capacity_bytes, shrink_bytes);
        assert_eq!(result.resize_generation, 2);

        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.geometry().capacity_bytes, shrink_bytes);
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), vec![0x11; 4096]);
        assert!(matches!(
            volume.read_blocks(&owner, blocks_per_chunk as u64 + 1, 1),
            Err(PoolRuntimeError::Bounds)
        ));

        let mut owner = owner;
        let result = owner.resize_volume("vol", 4 * 1024 * 1024).unwrap();
        assert_eq!(result.resize_generation, 3);
        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), vec![0x11; 4096]);
        assert_eq!(
            volume
                .read_blocks(&owner, blocks_per_chunk as u64 + 4, 1)
                .unwrap(),
            vec![0; 4096]
        );
        assert_eq!(
            volume
                .read_blocks(&owner, 2 * blocks_per_chunk as u64, 1)
                .unwrap(),
            vec![0; 4096]
        );
    }

    #[test]
    fn volume_map_point_selection_checks_unselected_rows() {
        const HEADER: usize = 8 + 2 + 1 + 2;
        const ENTRY: usize = 1 + 32 + 32;
        let children: BTreeMap<_, _> = [2_u8, 63, 64, 128, 255].into_iter().map(|digit| {
            (digit, ImmutableObjectRef {
                object_key: ObjectKey::from_bytes32([digit; 32]),
                digest: [digit ^ 1; 32],
            })
        }).collect();
        let mut bytes = encode_volume_map_node(&VolumeMapNode { level: 1, children: children.clone() });
        let seal = |bytes: &mut [u8]| {
            let (body, checksum) = bytes.split_at_mut(bytes.len() - CHECKSUM_LEN);
            checksum.copy_from_slice(blake3::hash(body).as_bytes());
        };
        // The historical decoder also accepts unique children out of order.
        let (first, rest) = bytes[HEADER..].split_at_mut(ENTRY);
        first.swap_with_slice(&mut rest[..ENTRY]);
        seal(&mut bytes);
        assert_eq!(decode_volume_map_node(&bytes).unwrap().children, children);
        for digit in 0..=u8::MAX {
            assert_eq!(select_volume_map_child(&bytes, 1, digit).unwrap(), children.get(&digit).copied());
        }
        assert!(select_volume_map_child(&bytes, 0, 63).is_err());
        let mut damaged = bytes.clone();
        damaged[HEADER + 4 * ENTRY + 1] ^= 1;
        assert!(select_volume_map_child(&damaged, 1, 63).is_err());
        // Duplicate an unselected digit after the selected row, with a valid checksum.
        bytes[HEADER + 4 * ENTRY] = 128;
        seal(&mut bytes);
        for digit in [63, 127] {
            assert!(matches!(select_volume_map_child(&bytes, 1, digit),
                Err(PoolRuntimeError::InvalidVolume("volume-map node contains a duplicate child"))));
        }
    }

    #[test]
    fn volume_map_depth_grows_shrinks_and_restores_across_radix_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 78);
        let boundary = 256 * VOLUME_CHUNK_SIZE as u64;
        let high = boundary / 4096;
        assert_eq!(VolumeGeometry::new(boundary).unwrap().map_level(), 0);
        assert_eq!(VolumeGeometry::new(boundary + 4096).unwrap().map_level(), 1);
        assert_eq!(
            VolumeGeometry::new(u64::MAX - 4095).unwrap().map_level(),
            volume_map_wire::MAX_LEVEL
        );

        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x17; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let original = volume.root.map_root.unwrap();
        assert_eq!(
            load_volume_map_node(&owner.pool, original, 0)
                .unwrap()
                .children
                .len(),
            1
        );
        owner.create_volume_snapshot("vol@small").unwrap();
        owner.resize_volume("vol", boundary + 4096).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        assert_eq!(
            load_volume_map_node(&owner.pool, volume.root.map_root.unwrap(), 1)
                .unwrap()
                .children,
            BTreeMap::from([(0, original)])
        );
        assert_eq!(volume.read_blocks(&owner, high, 1).unwrap(), [0; 4096]);
        volume
            .write_blocks(&owner, high - 1, &[0x28; 4096])
            .unwrap();
        volume.write_blocks(&owner, high, &[0x39; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("vol@large").unwrap();

        assert!(owner.resize_volume("vol", boundary - 4096).is_err());
        let mut volume = owner.open_volume("vol").unwrap();
        volume.zero_blocks(&owner, high - 1, 2).unwrap();
        volume.flush(&mut owner).unwrap();
        owner.resize_volume("vol", boundary - 4096).unwrap();
        let mut owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.geometry.map_level(), 0);
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x17; 4096]);
        owner.resize_volume("vol", boundary + 4096).unwrap();
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, high - 1, 2).unwrap(), [0; 8192]);
        owner.restore_volume_snapshot("vol@large").unwrap();
        let mut owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(
            volume.read_blocks(&owner, high - 1, 1).unwrap(),
            [0x28; 4096]
        );
        assert_eq!(volume.read_blocks(&owner, high, 1).unwrap(), [0x39; 4096]);
        owner.restore_volume_snapshot("vol@small").unwrap();
        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.map_root, Some(original));
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x17; 4096]);
    }

    #[test]
    fn volume_resize_refuses_noop_invalid_and_non_volume_targets() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 9);
        assert!(matches!(
            owner.resize_volume("vol", 4 * 1024 * 1024),
            Err(PoolRuntimeError::InvalidVolume(
                "requested capacity already matches committed capacity"
            ))
        ));
        assert!(matches!(
            owner.resize_volume("vol", 1),
            Err(PoolRuntimeError::InvalidVolume(
                "capacity must be aligned to 4096 bytes"
            ))
        ));
        owner
            .create_dataset_with_root(
                "filesystem",
                DatasetId::from_bytes([10; 16]),
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"filesystem-root",
            )
            .unwrap();
        let non_volume = owner.resize_volume("filesystem", 8 * 1024 * 1024);
        assert!(
            matches!(
                non_volume,
                Err(PoolRuntimeError::WrongRootType {
                    expected: DatasetRootKind::Volume,
                    actual: DatasetRootKind::Filesystem,
                    ..
                })
            ),
            "unexpected non-volume resize result: {non_volume:?}"
        );
    }

    #[test]
    fn admitted_volume_create_requires_the_same_parent_after_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let original = DatasetId::from_bytes([47; 16]);
        let replacement = DatasetId::from_bytes([48; 16]);
        let create_parent = |owner: &mut PoolRuntime, id| {
            owner.create_dataset_with_root(
                "parent", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
                SyncGuarantee::Local, 1, b"filesystem-root",
            ).unwrap();
        };
        let path = "parent/volume";
        create_parent(&mut owner, original);
        let admitted = owner.dataset_catalog().check_creation_parent(path).unwrap();
        assert_eq!(admitted, Some(original));
        owner.rename_dataset("parent", "previous").unwrap();
        create_parent(&mut owner, replacement);
        let mut owner = reopen(owner);
        let generation = owner.generation();
        let frontier = owner.pool.raw_member_next_records();
        let create = |owner: &mut PoolRuntime, parent| {
            owner.create_admitted_volume(path, parent, 8192, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local)
        };
        assert!(matches!(create(&mut owner, admitted), Err(PoolRuntimeError::InvalidVolume(
            "create parent identity changed during writable recovery"
        ))));
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert!(!owner.dataset_catalog().contains(path));

        let (id, geometry) = create(&mut owner, Some(replacement)).unwrap();
        let owner = reopen(owner);
        assert_eq!(owner.dataset_catalog().lookup(path), Ok(id));
        let volume = owner.open_volume(path).unwrap();
        assert_eq!(volume.geometry(), geometry);
        assert_eq!(geometry.capacity_bytes, 8192);
        assert_eq!(volume.read_blocks(&owner, 0, 2).unwrap(), vec![0; 8192]);
    }

    #[test]
    fn volume_destroy_removes_catalog_and_typed_root_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 10);

        assert_eq!(owner.destroy_volume("vol").unwrap().dataset_id, id);
        assert!(owner.dataset_catalog().lookup("vol").is_err());
        assert!(owner.dataset_root(id).is_none());

        let owner = reopen(owner);
        assert!(owner.dataset_catalog().lookup("vol").is_err());
        assert!(owner.dataset_root(id).is_none());
        assert!(owner.open_volume("vol").is_err());
    }

    #[test]
    fn volume_reclaim_protects_shared_snapshot_and_clone_graphs() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "source", 40);
        let mut volume = owner.open_volume("source").unwrap();
        volume.write_blocks(&owner, 0, &vec![0x5a; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("source@base").unwrap();
        let clone = owner.create_volume_clone("clone", "source@base").unwrap();

        let result = owner.destroy_volume_clone("clone").unwrap();
        assert_eq!(result.clone, clone);
        assert_eq!(result.reclaim.candidate_objects, 1);
        assert_eq!(result.reclaim.handed_off_objects, 1);
        assert_eq!(result.reclaim.pending_objects, 0);
        assert_eq!(result.reclaim.pending_plans, 0);
        assert!(result.reclaim.handoff_error.is_none());
        assert_eq!(
            owner
                .open_volume("source")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0x5a; 4096],
        );
        assert_eq!(owner.list_volume_snapshots().unwrap().len(), 1);

        let owner = reopen(owner);
        assert_eq!(
            owner
                .open_volume("source")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0x5a; 4096],
        );
        assert_eq!(owner.list_volume_snapshots().unwrap().len(), 1);
    }

    #[test]
    fn volume_reclaim_destroy_removes_graph_and_reuses_accounted_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let filesystem_id = DatasetId::from_bytes([46; 16]);
        owner
            .create_dataset_with_root(
                "filesystem",
                filesystem_id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"filesystem-root",
            )
            .unwrap();
        create_volume(&mut owner, "vol", 41);
        let mut volume = owner.open_volume("vol").unwrap();
        let blocks_per_chunk = VOLUME_CHUNK_SIZE as u64 / 4096;
        volume.write_blocks(&owner, 0, &vec![0x11; 4096]).unwrap();
        volume
            .write_blocks(&owner, blocks_per_chunk + 1, &vec![0x22; 4096])
            .unwrap();
        volume.flush(&mut owner).unwrap();

        let before = owner.pool().pool_stats();
        let released_reference = owner.root.dataset_roots.get(&volume.dataset_id).unwrap();
        let mut next = owner.root.clone();
        next.catalog.edit().destroy("vol").unwrap();
        next.dataset_roots.remove(&volume.dataset_id);
        next.generation = next_generation(next.generation).unwrap();
        let candidates = volume_reclaim_candidates(&owner.pool, released_reference, &next).unwrap();

        // A speculative consumer cannot keep a third reference to the
        // selected table through the next real administrative selection.
        drop(next);
        drop(volume);
        let result = owner.destroy_volume("vol").unwrap();
        assert_eq!(result.reclaim.candidate_objects, candidates.len() as u64);
        assert_eq!(result.reclaim.handed_off_objects, candidates.len() as u64);
        assert_eq!(result.reclaim.pending_objects, 0);
        assert_eq!(result.reclaim.pending_plans, 0);
        assert!(result.reclaim.handoff_error.is_none());
        for key in candidates {
            assert!(owner
                .pool()
                .get(DeviceIoClass::Data, key)
                .unwrap()
                .is_none());
        }
        let after = owner.pool().pool_stats();
        assert!(after.used_bytes < before.used_bytes);
        assert!(after.available_bytes > before.available_bytes);
        assert!(after.object_count < before.object_count);
        assert_eq!(
            owner
                .load_dataset_root(filesystem_id, DatasetRootKind::Filesystem)
                .unwrap(),
            b"filesystem-root",
        );

        create_volume(&mut owner, "replacement", 42);
        let mut replacement = owner.open_volume("replacement").unwrap();
        replacement
            .write_blocks(&owner, 0, &vec![0xa5; 4096])
            .unwrap();
        replacement.flush(&mut owner).unwrap();
        assert_eq!(
            owner
                .open_volume("replacement")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0xa5; 4096],
        );
    }

    #[test]
    fn standalone_idle_releases_selected_volume_debt_after_flush() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "released", 43);
        create_volume(&mut owner, "live", 44);
        {
            let mut released = owner.open_volume("released").unwrap();
            released.write_blocks(&owner, 0, &[0x43; 4096]).unwrap();
            released.flush(&mut owner).unwrap();
        }
        let mut live = owner.open_volume("live").unwrap();
        live.write_blocks(&owner, 0, &[0x44; 4096]).unwrap();
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "released");
        let generation = owner.generation();
        let frontier = owner.pool().raw_member_next_records();
        owner.service_standalone_raw_idle().unwrap();
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(owner.pending_volume_reclaim_objects(), candidates.len() as u64);

        live.flush(&mut owner).unwrap();
        for _ in 0..=candidates.len() {
            if owner.volume_reclaim_debt().pending_plans == 0 {
                break;
            }
            owner.service_standalone_raw_idle().unwrap();
        }
        assert_eq!(owner.volume_reclaim_debt().pending_plans, 0);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        assert_eq!(live.read_blocks(&owner, 0, 1).unwrap(), [0x44; 4096]);
        for key in candidates {
            assert!(owner.pool().get(DeviceIoClass::Data, key).unwrap().is_none());
        }
    }

    #[test]
    fn volume_reclaim_reopen_resumes_published_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 43);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![0x43; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();

        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "vol");
        assert_eq!(
            owner.pending_volume_reclaim_objects(),
            candidates.len() as u64,
        );

        let owner = reopen(owner);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        assert_eq!(
            owner.last_volume_reclaim_outcome().handed_off_objects,
            candidates.len() as u64,
        );
        assert!(owner.last_volume_reclaim_outcome().handoff_error.is_none());
        for key in candidates {
            assert!(owner
                .pool()
                .get(DeviceIoClass::Data, key)
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn writable_open_spends_append_credit_before_returning_owner() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "released", 43);
        create_volume(&mut owner, "retained", 44);
        for (name, value) in [("released", 0x43), ("retained", 0x44)] {
            let mut volume = owner.open_volume(name).unwrap();
            volume.write_blocks(&owner, 0, &[value; 4096]).unwrap();
            volume.flush(&mut owner).unwrap();
        }
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "released");
        assert!(!candidates.is_empty());
        let pending_generation = owner.generation();
        let pending_records = owner.pool().raw_member_next_records();
        let config = owner.pool().config().clone();
        let device = dir.path().join("device.img");
        drop(owner);

        let check_guard = |owner: &PoolRuntime| {
            let volume = owner.open_volume("retained").unwrap();
            assert_eq!(volume.read_blocks(owner, 0, 1).unwrap(), [0x44; 4096]);
        };
        let read_only = || {
            PoolRuntime::open_block_devices_read_only(
                dir.path(), std::slice::from_ref(&device), "tank",
                PoolRedundancyPolicy::default(), &StoreOptions::default(),
            ).unwrap()
        };
        let inspect = read_only();
        check_guard(&inspect);
        assert_eq!(inspect.generation(), pending_generation);
        assert_eq!(inspect.pool().raw_member_next_records(), pending_records);
        assert_eq!(inspect.pending_volume_reclaim_objects(), candidates.len() as u64);
        assert_eq!(inspect.last_volume_reclaim_outcome().handed_off_objects, 0);
        drop(inspect);

        let pool = Pool::open(config.clone(), PoolProperties::default(), &StoreOptions::default()).unwrap();
        assert_eq!(pool.raw_member_next_records(), pending_records);
        // Quote both sides on the same writable Pool incarnation. A cold
        // open can already withhold generation refill credit; do not
        // compare this quote to a warm writer's preceding allowance.
        let before = pool.raw_data_append_credit().unwrap().unwrap();
        let owner = PoolRuntime::open(pool).unwrap();
        let after = owner.pool().raw_data_append_credit().unwrap().unwrap();
        let recovered_records = owner.pool().raw_member_next_records();
        let recovered_generation = owner.generation();
        assert!(after < before, "append credit: {before} -> {after}");
        assert!(recovered_generation > pending_generation);
        let (&member, &first) = pending_records.iter().next().unwrap();
        assert_eq!(pending_records.len(), 1);
        let last = recovered_records[&member];
        assert!(last > first);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        let outcome = owner.last_volume_reclaim_outcome();
        assert_eq!(outcome.handed_off_objects, candidates.len() as u64);
        assert!(outcome.handoff_error.is_none());
        check_guard(&owner);
        println!("open recovery handed off {} objects; generation {pending_generation}->{recovered_generation}; \
                  next record {first}->{last}; append credit {before}->{after} ({} bytes spent)",
                 candidates.len(), before - after);
        drop(owner);

        let inspect = read_only();
        check_guard(&inspect);
        assert_eq!(inspect.generation(), recovered_generation);
        assert_eq!(inspect.pool().raw_member_next_records(), recovered_records);
        assert_eq!(inspect.pending_volume_reclaim_objects(), 0);
        drop(inspect);

        let pool = Pool::open(config, PoolProperties::default(), &StoreOptions::default()).unwrap();
        let before_clean_open = pool.raw_data_append_credit().unwrap();
        let owner = PoolRuntime::open(pool).unwrap();
        assert_eq!(owner.pool().raw_data_append_credit().unwrap(), before_clean_open);
        assert_eq!(owner.pool().raw_member_next_records(), recovered_records);
        assert_eq!(owner.generation(), recovered_generation);
        check_guard(&owner);
    }

    #[test]
    fn selected_file_grant_remains_held_across_writable_reclaim() {
        const GRANT: u64 = 4 << 20;
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let selected = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: 2,
            bytes: b"with selected file grant",
            unwritten_bytes: GRANT,
        };
        owner.publish_metadata_with_roots(&[selected]).unwrap();
        let selected_ref = owner.dataset_root(ROOT_DATASET_ID).unwrap();
        create_volume(&mut owner, "released", 43);
        let mut volume = owner.open_volume("released").unwrap();
        volume.write_blocks(&owner, 0, &[0x43; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "released");
        assert!(!candidates.is_empty());
        let pending_generation = owner.generation();
        let config = owner.pool().config().clone();
        let device = dir.path().join("device.img");
        drop(owner);

        let read_only = || PoolRuntime::open_block_devices_read_only(
            dir.path(), std::slice::from_ref(&device), "tank", PoolRedundancyPolicy::default(),
            &StoreOptions::default(),
        ).unwrap();
        let check_grant = |owner: &PoolRuntime| {
            assert_eq!(owner.dataset_root(ROOT_DATASET_ID), Some(selected_ref));
            assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), selected.bytes);
            assert_eq!(owner.filesystem_reserved_bytes(ROOT_DATASET_ID), GRANT);
            let physical = owner.physical_capacity().unwrap().available_bytes;
            let unreserved = owner.unreserved_capacity(std::iter::empty()).unwrap().available_bytes;
            let floor = owner.file_append_floor(GRANT).unwrap();
            assert!(floor > GRANT && physical > floor);
            assert_eq!(physical - unreserved, floor);
            // An unstaged release is not credit for a sibling.
            assert_eq!(owner.unreserved_capacity(std::iter::once((ROOT_DATASET_ID, 0))).unwrap().available_bytes, unreserved);
            floor
        };
        let inspect = read_only();
        assert_eq!(inspect.generation(), pending_generation);
        assert_eq!(inspect.pending_volume_reclaim_objects(), candidates.len() as u64);
        let floor = check_grant(&inspect);
        drop(inspect);

        let pool = Pool::open(config, PoolProperties::default(), &StoreOptions::default()).unwrap();
        let mut owner = PoolRuntime::open(pool).unwrap();
        assert!(owner.generation() > pending_generation);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        assert_eq!(owner.last_volume_reclaim_outcome().handed_off_objects, candidates.len() as u64);
        assert_eq!(check_grant(&owner), floor);
        println!("selected logical grant {GRANT}; withheld append floor {floor}; reclaimed {} objects", candidates.len());

        let released = DatasetRootUpdate { semantic_generation: 3, bytes: b"without file grant", unwritten_bytes: 0, ..selected };
        owner.publish_metadata_with_roots(&[released]).unwrap();
        drop(owner);
        let inspect = read_only();
        assert_eq!(inspect.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), released.bytes);
        assert_eq!(inspect.filesystem_reserved_bytes(ROOT_DATASET_ID), 0);
        assert_eq!(inspect.physical_capacity().unwrap(), inspect.unreserved_capacity(std::iter::empty()).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closed_ingest_startup_verifies_the_typed_root_without_resuming_volume_reclaim() {
        use std::os::unix::fs::FileExt;
        use tidefs_local_object_store::pool::{AdmittedPoolMember, AdmittedPoolOpen};
        use tidefs_local_object_store::pool_label::POOL_LABEL_SIZE;

        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let grant = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: 2,
            bytes: b"selected grant",
            unwritten_bytes: 4 << 20,
        };
        owner.publish_metadata_with_roots(&[grant]).unwrap();
        create_volume(&mut owner, "released", 43);
        let mut volume = owner.open_volume("released").unwrap();
        volume.write_blocks(&owner, 0, &[0x43; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "released");
        assert!(!candidates.is_empty());
        let selected_generation = owner.generation();
        let mut unselected = owner.root.clone();
        unselected.generation = next_generation(selected_generation).unwrap();
        Arc::make_mut(&mut unselected.volume_reclaim_cursors).clear();
        owner.pool.raw_primary_store_mut().put(canonical_pool_root_key(), &encode_pool_root(&unselected)).unwrap();
        owner.pool.sync_all().unwrap();
        let frontier = owner.pool.raw_member_next_records();
        let config = owner.pool.config().clone();
        drop(owner);

        let member = config.devices[0].path.clone();
        let before = std::fs::read(&member).unwrap();
        let file = OpenOptions::new().read(true).write(true).open(&member).unwrap();
        let mut label = vec![0; POOL_LABEL_SIZE];
        file.read_exact_at(&mut label, 0).unwrap();
        let options = StoreOptions::default();
        let mut closed = PoolRuntime::open(Pool::open_admitted(
            config.clone(), PoolProperties::default(), &options,
            AdmittedPoolOpen::IngestStartupInspection,
            [(member.clone(), AdmittedPoolMember { file, selected_label: label })].into(),
        ).unwrap()).unwrap();
        assert_eq!(closed.generation(), selected_generation);
        assert_eq!(closed.ingest_startup_root_identity(), Some(closed.pool.read_ingest_startup_root().unwrap().1));
        assert!(closed.raw_canonical_birth.is_none());
        assert_eq!(closed.pending_volume_reclaim_objects(), candidates.len() as u64);
        assert_eq!(closed.pool.raw_member_next_records(), frontier);
        let read_only = PoolRuntime::open(Pool::open_read_only_existing(
            config.clone(), PoolProperties::default(), &options,
        ).unwrap()).unwrap();
        let available = closed.unreserved_capacity(std::iter::empty()).unwrap().available_bytes;
        let uncharged = read_only.unreserved_capacity(std::iter::empty()).unwrap().available_bytes;
        assert!(available > 0 && available < uncharged);
        assert_eq!(closed.filesystem_reserved_bytes(ROOT_DATASET_ID), grant.unwritten_bytes);
        assert_eq!(closed.physical_capacity().unwrap().available_bytes - available,
            closed.file_append_floor(grant.unwritten_bytes).unwrap());
        drop(read_only);
        assert!(closed.pool_mut().sync_data().is_err());
        drop(closed);
        assert!(std::fs::read(&member).unwrap() == before);

        let normal = PoolRuntime::open(Pool::open(config, PoolProperties::default(), &options).unwrap()).unwrap();
        assert_eq!(normal.pending_volume_reclaim_objects(), 0);
        assert_eq!(normal.last_volume_reclaim_outcome().handed_off_objects, candidates.len() as u64);
    }

    #[test]
    fn singleton_reopen_leaves_volume_reclaim_pending_at_the_file_grant_floor() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let grant = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: 2,
            bytes: b"grant",
            unwritten_bytes: 4 << 20,
        };
        owner.publish_metadata_with_roots(&[grant]).unwrap();
        create_volume(&mut owner, "released", 43);
        let mut volume = owner.open_volume("released").unwrap();
        volume.write_blocks(&owner, 0, &[0x43; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "released");
        assert!(!candidates.is_empty());
        let floor = owner.held_administrative_payload_bytes().unwrap();

        // A complete, newer root frame without its selecting receipt is not
        // a grant release. Put it at the Store layer to construct that cut.
        let key = canonical_pool_root_key();
        let selected = owner.pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
        let mut prepared = owner.root.clone();
        prepared.generation = next_generation(prepared.generation).unwrap();
        prepared.file_reservations.set(ROOT_DATASET_ID, 0).unwrap();
        let prepared = encode_pool_root(&prepared);
        owner.pool.raw_primary_store_mut().put(key, &prepared).unwrap();

        // Manufacture append pressure without changing the selected grant or
        // cursor. Raw filler is fixture setup, not an admitted competing write.
        let filler = vec![0x5a; 1 << 20];
        for n in 0..64_u64 {
            let credit = owner.pool.raw_data_append_credit().unwrap().unwrap();
            if credit <= floor {
                break;
            }
            let len = (credit - floor).min(filler.len() as u64) as usize;
            let key = ObjectKey::from_name(&n.to_le_bytes());
            owner.pool.raw_primary_store_mut().put(key, &filler[..len]).unwrap();
            owner.pool.sync_all().unwrap();
        }
        let generation = owner.generation();
        let frontier = owner.pool.raw_member_next_records();
        let config = owner.pool.config().clone();
        let opts = StoreOptions::default();
        let open = || Pool::open(config.clone(), PoolProperties::default(), &opts).unwrap();
        drop(owner);

        let pool = open();
        let credit = pool.raw_data_append_credit().unwrap().unwrap();
        assert!(credit <= floor && credit > floor - 16 * 1024, "credit={credit} floor={floor}");
        assert_eq!(pool.raw_member_next_records(), frontier);
        assert_eq!(pool.raw_primary_store().get(key).unwrap().as_deref(), Some(prepared.as_slice()));
        assert_eq!(pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap(), Some(selected));
        let mut owner = PoolRuntime::open(pool).unwrap();
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert_eq!(owner.filesystem_reserved_bytes(ROOT_DATASET_ID), grant.unwritten_bytes);
        assert_eq!(owner.pending_volume_reclaim_objects(), candidates.len() as u64);
        assert_eq!(owner.last_volume_reclaim_outcome().handed_off_objects, 0);
        assert!(owner.last_volume_reclaim_outcome().handoff_error.is_none());
        for key in &candidates {
            assert!(owner.pool.get(DeviceIoClass::Data, *key).unwrap().is_some());
        }

        let release = DatasetRootUpdate { semantic_generation: 3, bytes: b"released grant", unwritten_bytes: 0, ..grant };
        owner.publish_metadata_with_roots(&[release]).unwrap();
        drop(owner);
        let owner = PoolRuntime::open(open()).unwrap();
        assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), release.bytes);
        assert_eq!(owner.filesystem_reserved_bytes(ROOT_DATASET_ID), 0);
        assert_eq!(owner.last_volume_reclaim_outcome().handed_off_objects, candidates.len() as u64);
        assert_eq!(owner.last_volume_reclaim_outcome().pending_plans, 0);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        for key in candidates {
            assert!(owner.pool.get(DeviceIoClass::Data, key).unwrap().is_none());
        }
        println!("cold Data credit {credit} versus held floor {floor}; reclaim waited for release");
    }

    #[test]
    fn mirror_open_preserves_selected_file_grant_during_volume_reclaim() {
        for (extra, funded) in [(1024, false), (24_576, false), (512 << 10, true)] {
            let dir = tempfile::tempdir().unwrap();
            let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
            for image in &images {
                OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                    .set_len(16 << 20).unwrap();
            }
            let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
            let opts = StoreOptions::default();
            let mut owner = PoolRuntime::open_block_devices(dir.path(), &images, "tank", policy, &opts).unwrap();
            assert!(owner.pool.has_complete_raw_protection_mirror());
            const GRANT: u64 = 4 << 20;
            owner.create_dataset_with_root(
                "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
            ).unwrap();
            owner.publish_metadata_with_roots(&[DatasetRootUpdate {
                dataset_id: ROOT_DATASET_ID,
                kind: DatasetRootKind::Filesystem,
                semantic_generation: 2,
                bytes: b"grant",
                unwritten_bytes: GRANT,
            }]).unwrap();
            for (name, value) in [("released", 43), ("retained", 44)] {
                create_volume(&mut owner, name, value);
                let mut vol = owner.open_volume(name).unwrap();
                vol.write_blocks(&owner, 0, &[value; 4096]).unwrap();
                vol.flush(&mut owner).unwrap();
            }
            let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "released");
            let floor = owner.held_administrative_payload_bytes().unwrap();
            assert!(floor > GRANT && !candidates.is_empty());
            // Adjust both append tails without altering the selected grant or cursor.
            let filler = vec![0x5a; 512 << 10];
            for n in 0..96_u64 {
                let credit = owner.pool.raw_data_append_credit().unwrap().unwrap();
                if credit <= floor + extra + 2048 {
                    break;
                }
                let len = (credit - floor - extra - 768).min(filler.len() as u64) as usize;
                let key = ObjectKey::from_name(&n.to_le_bytes());
                owner.pool.put(DeviceIoClass::Data, key, &filler[..len]).unwrap();
            }
            let config = owner.pool.config().clone();
            let generation = owner.generation();
            let frontier = owner.pool.raw_member_next_records();
            drop(owner);
            let ro = PoolRuntime::open_block_devices_read_only(dir.path(), &images, "tank", policy, &opts).unwrap();
            assert_eq!(ro.pending_volume_reclaim_objects(), candidates.len() as u64);
            assert_eq!(ro.generation(), generation);
            assert_eq!(ro.pool.raw_member_next_records(), frontier);
            drop(ro);
            let pool = Pool::open(config, PoolProperties::default(), &opts).unwrap();
            assert!(pool.has_complete_raw_protection_mirror());
            let before = pool.raw_data_append_credit().unwrap().unwrap();
            let owner = PoolRuntime::open(pool).unwrap();
            let after = owner.pool.raw_data_append_credit().unwrap().unwrap();
            let outcome = owner.last_volume_reclaim_outcome();
            assert_eq!(owner.filesystem_reserved_bytes(ROOT_DATASET_ID), GRANT);
            assert!(owner.open_volume("released").is_err());
            let vol = owner.open_volume("retained").unwrap();
            assert_eq!(vol.read_blocks(&owner, 0, 1).unwrap(), [44; 4096]);
            println!("target={extra} floor={floor} credit={before}->{after} frontier_changed={} reopen_required={} outcome={outcome:?}",
                owner.pool.raw_member_next_records() != frontier, owner.publication_requires_reopen());
            assert!(before >= floor && before - floor <= extra + 2048);
            assert!(after >= floor);
            assert!(!owner.publication_requires_reopen());
            assert!(outcome.handoff_error.is_none());
            if funded {
                assert!(owner.generation() > generation);
                assert_eq!(outcome.handed_off_objects, candidates.len() as u64);
                assert_eq!(outcome.pending_plans, 0);
            } else {
                assert_eq!(owner.generation(), generation);
                assert_eq!(owner.pool.raw_member_next_records(), frontier);
                assert_eq!(after, before);
                assert_eq!(outcome.handed_off_objects, 0);
                assert_eq!(outcome.pending_objects, candidates.len() as u64);
                assert_eq!(outcome.pending_plans, 1);
            }
        }
    }

    #[test]
    fn volume_reclaim_retry_protects_recreated_object_lifetime() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let volume_id = create_volume(&mut owner, "vol", 47);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![0x47; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "vol");

        owner
            .create_volume(
                "vol",
                volume_id,
                4 * 1024 * 1024,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        let mut replacement = owner.open_volume("vol").unwrap();
        replacement
            .write_blocks(&owner, 0, &vec![0x47; 4096])
            .unwrap();
        replacement.flush(&mut owner).unwrap();

        let live_keys: BTreeSet<_> = owner
            .canonical_root_object_keys()
            .unwrap()
            .into_iter()
            .collect();
        let reprotected = candidates
            .iter()
            .filter(|key| live_keys.contains(key))
            .count();
        assert!(reprotected > 0);

        let outcome = owner.resume_volume_reclaim(VOLUME_RECLAIM_HANDOFF_LIMIT, volume_retirement::ReleaseScope::Online);
        assert_eq!(
            outcome.handed_off_objects,
            (candidates.len() - reprotected) as u64,
        );
        assert_eq!(outcome.pending_objects, 0);
        assert_eq!(outcome.pending_plans, 0);
        assert!(outcome.handoff_error.is_none());
        assert_eq!(
            owner
                .open_volume("vol")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0x47; 4096],
        );

        let owner = reopen(owner);
        assert_eq!(
            owner
                .open_volume("vol")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0x47; 4096],
        );
    }

    #[test]
    fn volume_reclaim_reopen_finishes_completed_cursor_after_plan_delete() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 45);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![0x45; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();

        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "vol");
        let cursor = owner.root.volume_reclaim_cursors[0];
        for key in &candidates {
            owner.pool_mut().delete(DeviceIoClass::Data, *key).unwrap();
        }
        let mut next = owner.root.clone();
        next.generation = next_generation(next.generation).unwrap();
        Arc::make_mut(&mut next.volume_reclaim_cursors)[0].next_index = candidates.len() as u64;
        owner.publish_root(next).unwrap();
        owner
            .pool_mut()
            .delete(DeviceIoClass::Data, cursor.plan.object_key)
            .unwrap();

        let owner = reopen(owner);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        assert_eq!(owner.last_volume_reclaim_outcome().pending_plans, 0);
        assert!(owner.last_volume_reclaim_outcome().handoff_error.is_none());
        assert!(owner
            .pool()
            .get(DeviceIoClass::Data, cursor.plan.object_key)
            .unwrap()
            .is_none());
    }

    #[test]
    fn full_singleton_can_finish_a_completed_release_cursor() {
        exercise_full_singleton_release_cursor(false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn mounted_cursor_preserves_the_private_volume_and_refuses_unsafe_cuts() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.pool.set_low_watermark_bytes(0);
        let live_id = create_volume(&mut owner, "live", 44);
        create_volume(&mut owner, "victim", 45);
        let mut live = owner.open_volume("live").unwrap();
        live.write_blocks(&owner, 0, &[0x44; 4096]).unwrap();
        live.write_blocks(&owner, u64::from(volume_ranges::BLOCKS), &[0x55; 4096]).unwrap();
        live.flush(&mut owner).unwrap();
        let mut victim = owner.open_volume("victim").unwrap();
        victim.write_blocks(&owner, 0, &[0x45; 4096]).unwrap();
        victim.flush(&mut owner).unwrap();
        drop(victim);
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "victim");
        let cursor = owner.root.volume_reclaim_cursors[0];
        let (canonical, receipt) = owner.pool.get_with_current_receipt(DeviceIoClass::Data,
            canonical_pool_root_key()).unwrap().unwrap();
        assert_eq!(owner.selected_canonical_digest, Some(receipt.payload_digest));
        assert_eq!(decode_pool_root(&canonical).unwrap().volume_reclaim_cursors.as_slice(), &[cursor]);
        assert_eq!(load_volume_reclaim_plan(&owner.pool, cursor.plan).unwrap(), candidates);
        let claim = std::fs::File::create(dir.path().join("claim")).unwrap();
        owner.pool.admit_fixture_host(claim).unwrap();
        let host = owner.pool.join_host_io(Some(1)).unwrap();
        live.write_blocks(&owner, 0, &[0x74; 4096]).unwrap();
        let paid = live.claim.reserved_bytes();
        assert_ne!(paid, 0);
        let selected = owner.dataset_root(live_id).unwrap();
        let generation = owner.generation();
        let frontier = owner.pool.raw_member_next_records();
        let debt = owner.volume_reclaim_debt();
        let refused = |owner: &PoolRuntime| {
            assert_eq!(owner.generation(), generation);
            assert_eq!(owner.volume_reclaim_debt(), debt);
            assert_eq!(owner.pool.raw_member_next_records(), frontier);
            assert_eq!(owner.dataset_root(live_id), Some(selected));
            assert!(!owner.publication_requires_reopen());
        };
        assert_eq!(owner.resume_mounted_volume_reclaim(16).unwrap(), 0, "not administrative authority");
        {
            let ordinary = host.transactions().try_checkpoint().unwrap();
            assert_eq!(owner.resume_hosted_private_volume_release(&ordinary, 16).unwrap(), 0);
        }
        {
            let pending = live.pin_local_flush_map(&owner).unwrap().expect("detached predecessor");
            let turn = host.transactions().try_maintenance().unwrap();
            assert_eq!(owner.resume_hosted_private_volume_release(&turn, 16).unwrap(), 0);
            drop(pending);
        }
        {
            let seal = live.claim.pin_volume(&owner).unwrap().unwrap();
            let turn = host.transactions().try_maintenance().unwrap();
            assert_eq!(owner.resume_hosted_private_volume_release(&turn, 16).unwrap(), 0);
            drop(seal);
        }
        {
            let mut fixed_only = owner.payload_claim();
            fixed_only.replace(&owner, 4096, 4096).unwrap();
            let turn = host.transactions().try_maintenance().unwrap();
            assert_eq!(owner.resume_hosted_private_volume_release(&turn, 16).unwrap(), 0);
        }
        refused(&owner);
        {
            let turn = host.transactions().try_maintenance().unwrap();
            let exclusion = owner.pool.hold_private_cursor_reads(&turn).unwrap().unwrap();
            assert!(!owner.pool.try_retire_private_cursor(&exclusion, &candidates, |_| true,
                owner.canonical_root_len as usize, u64::MAX).unwrap());
        }
        refused(&owner);
        assert_eq!(live.claim.reserved_bytes(), paid);
        assert_eq!(live.read_blocks(&owner, 0, 1).unwrap(), [0x74; 4096]);
        {
            let turn = host.transactions().try_maintenance().unwrap();
            assert_eq!(owner.resume_hosted_private_volume_release(&turn, 16).unwrap(), candidates.len());
        }
        assert_eq!(owner.generation(), generation + 1);
        assert_eq!(owner.dataset_root(live_id), Some(selected));
        assert_eq!(live.claim.reserved_bytes(), paid);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        assert!(candidates.iter().all(|&key| owner.pool.raw_retirement_slots_empty(key)));
        live.flush(&mut owner).unwrap();
        assert_eq!(live.claim.reserved_bytes(), 0);
        assert_ne!(owner.dataset_root(live_id), Some(selected));
        assert_eq!(live.read_blocks(&owner, 0, 1).unwrap(), [0x74; 4096]);
    }

    #[test]
    fn full_singleton_replays_completed_release_after_inventory_selection() {
        exercise_full_singleton_release_cursor(true);
    }

    fn exercise_full_singleton_release_cursor(reopen_after_inventory: bool) {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = match std::env::var_os("TIDEFS_TEST_COMPLETED_RELEASE_MEMBER") {
            #[cfg(target_os = "linux")]
            Some(path) => {
                use std::os::unix::fs::FileTypeExt;
                let member = PathBuf::from(path);
                assert!(member.metadata().unwrap().file_type().is_block_device());
                PoolRuntime::open_block_devices(
                    dir.path(), &[member], "tank", PoolRedundancyPolicy::default(), &StoreOptions::default(),
                ).unwrap()
            }
            _ => runtime(dir.path()),
        };
        owner.pool.set_low_watermark_bytes(0);
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        owner.publish_metadata_with_roots(&[DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: 2,
            bytes: b"grant",
            unwritten_bytes: 1 << 20,
        }]).unwrap();
        create_volume(&mut owner, "live", 44);
        create_volume(&mut owner, "victim", 45);
        let mut live = owner.open_volume("live").unwrap();
        live.write_blocks(&owner, 0, &[0x44; 4096]).unwrap();
        live.flush(&mut owner).unwrap();
        let mut victim = owner.open_volume("victim").unwrap();
        victim.write_blocks(&owner, 0, &[0x45; 4096]).unwrap();
        victim.flush(&mut owner).unwrap();
        drop(victim);

        // Leave an earlier reusable run separate from today's append tail.
        let padding = vec![0x5a; 512 << 10];
        let retired: Vec<_> = (0..16_u8).map(|id| ObjectKey::from_name(&[b'r', id])).collect();
        for &key in &retired {
            owner.pool.put(DeviceIoClass::Data, key, &padding).unwrap();
        }
        owner.pool.sync_all().unwrap();
        assert_eq!(owner.pool.try_delete_unreachable_raw_batch(&retired, |_| true, None).unwrap(), retired);
        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "victim");
        assert_eq!(owner.resume_mounted_volume_reclaim(16).unwrap(), candidates.len());
        let cursor = owner.root.volume_reclaim_cursors[0];
        assert_eq!(cursor.next_index, cursor.candidate_count);
        assert!(owner.pool.get_with_current_receipt(DeviceIoClass::Data, cursor.plan.object_key).unwrap().is_some());
        let floor = owner.held_administrative_payload_bytes().unwrap();
        for n in 0..128_u8 {
            let available = owner.pool.raw_data_append_credit().unwrap().unwrap();
            if available <= floor + 16 * 1024 { break; }
            let len = (available - floor - 16 * 1024).min(padding.len() as u64) as usize;
            owner.pool.raw_primary_store_mut().put(ObjectKey::from_name(&[b'p', n]), &padding[..len]).unwrap();
        }
        owner.pool.sync_all().unwrap();
        // A raw segment boundary may charge additional seal bytes. Close
        // that seam before making the last small, ordinary append steps.
        for n in 0..192_u8 {
            let available = owner.pool.raw_data_append_credit().unwrap().unwrap();
            if available <= floor + 384 { break; }
            owner.pool.raw_primary_store_mut().put(ObjectKey::from_name(&[b's', n]), &[]).unwrap();
        }
        owner.pool.sync_all().unwrap();
        let credit = owner.pool.raw_data_append_credit().unwrap().unwrap();
        assert!((floor..=floor + 384).contains(&credit), "credit {credit}, floor {floor}");
        let mut next = owner.root.clone();
        Arc::make_mut(&mut next.volume_reclaim_cursors).clear();
        next.member_next_records = owner.pool.raw_member_next_records();
        let next_len = encode_pool_root(&next).len();
        let frontier = owner.pool.raw_member_next_records();
        assert!(!owner.pool.try_retire_before_checkpoint(
            &[cursor.plan.object_key], |bytes| blake3::hash(bytes).as_bytes() == &cursor.plan.digest,
            &[], next_len, floor,
        ).unwrap(), "the serial retirement must not fit");
        assert_eq!(frontier, owner.pool.raw_member_next_records());
        let generation = owner.generation();
        if reopen_after_inventory {
            // Stop after the ordinary inventory barrier but before the
            // canonical root publication; a new owner must finish cleanup.
            let expected = *blake3::hash(&encode_pool_root(&owner.root)).as_bytes();
            let demand = floor + owner.pool.data_object_append_cost(next_len as u64).unwrap();
            assert!(owner.pool.checkpoint_released_volume_pairs(
                &[cursor.plan.object_key], expected, demand,
                |bytes| blake3::hash(bytes).as_bytes() == &cursor.plan.digest,
            ).unwrap());
            let config = owner.pool.config().clone();
            drop(live);
            drop(owner);
            let inspect = PoolRuntime::open(Pool::open_read_only_existing(
                config.clone(), PoolProperties::default(), &StoreOptions::default(),
            ).unwrap()).unwrap();
            assert_eq!(inspect.generation(), generation);
            assert_eq!(inspect.volume_reclaim_debt(), VolumeReclaimDebt { pending_objects: 0, pending_plans: 1 });
            assert!(inspect.pool.raw_retirement_slots_empty(cursor.plan.object_key));
            assert_eq!(inspect.open_volume("live").unwrap().read_blocks(&inspect, 0, 1).unwrap(), [0x44; 4096]);
            drop(inspect);
            owner = PoolRuntime::open(Pool::open(config, PoolProperties::default(), &StoreOptions::default()).unwrap()).unwrap();
            live = owner.open_volume("live").unwrap();
        } else {
            assert_eq!(owner.resume_mounted_volume_reclaim(16).unwrap(), 1, "completed cursor stalled at {credit} with {floor} held");
        }
        assert_eq!(owner.generation(), generation + 1);
        assert_eq!(owner.volume_reclaim_debt(), VolumeReclaimDebt::default());
        assert!(owner.pool.raw_retirement_slots_empty(cursor.plan.object_key));
        assert!(owner.pool.raw_data_append_credit().unwrap().unwrap() >= floor);
        assert_eq!(live.read_blocks(&owner, 0, 1).unwrap(), [0x44; 4096]);
        let config = owner.pool.config().clone();
        drop(live);
        drop(owner);
        let cold = PoolRuntime::open(Pool::open_read_only_existing(
            config, PoolProperties::default(), &StoreOptions::default(),
        ).unwrap()).unwrap();
        assert_eq!(cold.generation(), generation + 1);
        assert_eq!(cold.volume_reclaim_debt(), VolumeReclaimDebt::default());
        assert!(cold.pool.raw_retirement_slots_empty(cursor.plan.object_key));
        assert!(!cold.dataset_catalog().contains("victim"));
        assert_eq!(cold.filesystem_reserved_bytes(ROOT_DATASET_ID), 1 << 20);
        assert_eq!(cold.open_volume("live").unwrap().read_blocks(&cold, 0, 1).unwrap(), [0x44; 4096]);
    }

    #[test]
    fn invalid_selected_dependency_refuses_runtime_open_before_reclaim() {
        const ROOT: &[u8] = b"selected filesystem dependency";
        const CASES: [(Option<&[u8]>, &str); 2] = [
            (None, "referenced immutable object is missing"),
            (Some(b"valid object with the wrong payload"), "referenced immutable-object digest differs"),
        ];
        for (replacement, reason) in CASES {
            let dir = tempfile::tempdir().unwrap();
            let mut owner = runtime(dir.path());
            owner.create_dataset_with_root(
                "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, ROOT,
            ).unwrap();
            let reference = owner.dataset_root(ROOT_DATASET_ID).unwrap();
            let (_, original) = owner.pool.get_with_current_receipt(
                DeviceIoClass::Data, reference.object_key,
            ).unwrap().unwrap();
            create_volume(&mut owner, "released", 43);
            let mut volume = owner.open_volume("released").unwrap();
            volume.write_blocks(&owner, 0, &[0x43; 4096]).unwrap();
            volume.flush(&mut owner).unwrap();
            let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "released");
            assert!(!candidates.is_empty());
            let pending_generation = owner.generation();
            let config = owner.pool().config().clone();
            let mut pool = owner.pool;
            // Change the dependency, not the selected canonical descriptor.
            match replacement {
                None => assert!(pool.delete(DeviceIoClass::Data, reference.object_key).unwrap()),
                Some(bytes) => { pool.put(DeviceIoClass::Data, reference.object_key, bytes).unwrap(); }
            }
            pool.sync_all().unwrap();
            let open = || Pool::open(config.clone(), PoolProperties::default(), &StoreOptions::default()).unwrap();
            let frontier = pool.raw_member_next_records();
            drop(pool);

            let pool = open();
            assert_eq!(pool.raw_member_next_records(), frontier);
            let (selected, pending) = pool.read_canonical_root_for_open().unwrap();
            assert!(pending.is_none());
            assert_eq!(decode_pool_root(selected.as_deref().unwrap()).unwrap().generation, pending_generation);
            assert!(matches!(PoolRuntime::open(pool), Err(PoolRuntimeError::CorruptRoot(message)) if message == reason));

            let mut pool = open();
            assert_eq!(pool.raw_member_next_records(), frontier);
            assert_eq!(pool.read_canonical_root_for_open().unwrap().0, selected);
            for key in &candidates {
                assert!(pool.get(DeviceIoClass::Data, *key).unwrap().is_some());
            }
            // Restore the exact bytes under a fresh placement receipt without
            // republishing the canonical root. Digest-only open will accept
            // this; a recovery hold bound to the old receipt must not.
            let (_, replacement) = pool.put_with_receipt(
                DeviceIoClass::Data, reference.object_key, ROOT,
            ).unwrap();
            assert!(replacement.generation > original.generation);
            assert_eq!(replacement.payload_digest, original.payload_digest);
            pool.sync_all().unwrap();
            drop(pool);
            let pool = open();
            assert_eq!(pool.read_canonical_root_for_open().unwrap().0, selected);
            assert_eq!(pool.get_with_current_receipt(DeviceIoClass::Data, reference.object_key).unwrap(),
                Some((ROOT.to_vec(), replacement)));
            let owner = PoolRuntime::open(pool).unwrap();
            assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), ROOT);
            assert_eq!(owner.last_volume_reclaim_outcome().handed_off_objects, candidates.len() as u64);
            assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        }
    }

    #[test]
    fn volume_reclaim_corrupt_plan_fails_closed_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 44);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![0x44; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();

        let candidates = publish_volume_destroy_with_pending_reclaim(&mut owner, "vol");
        let plan = owner.root.volume_reclaim_cursors[0].plan;
        owner
            .pool_mut()
            .put(
                DeviceIoClass::Data,
                plan.object_key,
                b"corrupt reclaim plan",
            )
            .unwrap();
        owner.pool_mut().sync_all().unwrap();

        let owner = reopen(owner);
        assert_eq!(
            owner.pending_volume_reclaim_objects(),
            candidates.len() as u64,
        );
        assert_eq!(owner.last_volume_reclaim_outcome().handed_off_objects, 0);
        assert!(owner
            .last_volume_reclaim_outcome()
            .handoff_error
            .as_deref()
            .is_some_and(|error| error.contains("digest differs")));
        for key in candidates {
            assert!(owner
                .pool()
                .get(DeviceIoClass::Data, key)
                .unwrap()
                .is_some());
        }
    }

    #[test]
    fn readonly_volume_snapshot_survives_sibling_publication_on_a_writable_pool() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 11);
        let mut live = owner.open_volume("vol").unwrap();
        live.write_blocks(&owner, 0, &[0x11; 4096]).unwrap();
        live.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("vol@saved").unwrap();

        let mut snapshot = owner.open_volume_snapshot_export("vol@saved").unwrap();
        assert!(snapshot.export_read_only());
        let generation = owner.generation();
        assert!(snapshot.write_blocks(&owner, 0, &[0x33; 4096]).is_err());
        assert!(snapshot.zero_blocks(&owner, 0, 1).is_err());
        assert!(snapshot.flush(&mut owner).is_err());
        assert!(matches!(owner.destroy_volume_snapshot("vol@saved"), Err(PoolRuntimeError::VolumeExportActive { .. })));
        assert!(matches!(owner.rename_dataset("vol", "renamed"), Err(PoolRuntimeError::VolumeExportActive { .. })));
        assert_eq!(owner.generation(), generation);

        // Snapshot installation advances the live source's predecessor.
        let mut live = owner.open_volume("vol").unwrap();
        live.write_blocks(&owner, 0, &[0x22; 4096]).unwrap();
        live.flush(&mut owner).unwrap();
        assert!(owner.generation() > generation);
        assert_eq!(snapshot.read_blocks(&owner, 0, 1).unwrap(), vec![0x11; 4096]);
        drop(snapshot);
        owner.destroy_volume_snapshot("vol@saved").unwrap();
    }

    #[test]
    fn volume_snapshot_restore_reopens_exact_bytes_geometry_and_keeps_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let volume_id = create_volume(&mut owner, "vol", 11);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![0x11; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();

        let created = owner.create_volume_snapshot("vol@before").unwrap();
        assert_eq!(created.source_dataset_id, volume_id);
        assert_eq!(created.source_kind, DatasetRootKind::Volume);
        assert_eq!(created.snapshot_generation, 1);
        assert_eq!(created.geometry.capacity_bytes, 4 * 1024 * 1024);

        let mut owner = reopen(owner);
        assert_eq!(
            owner.list_volume_snapshots().unwrap(),
            vec![created.clone()]
        );
        owner.resize_volume("vol", 8 * 1024 * 1024).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![0x22; 4096]).unwrap();
        volume
            .write_blocks(&owner, 1024, &vec![0x33; 4096])
            .unwrap();
        volume.flush(&mut owner).unwrap();

        let restored = owner.restore_volume_snapshot("vol@before").unwrap();
        assert_eq!(restored.geometry, created.geometry);
        assert!(restored.generation > created.source_generation);
        assert!(restored.resize_generation > 2);
        assert_eq!(restored.snapshot_generation, created.snapshot_generation);
        assert_eq!(
            owner.list_volume_snapshots().unwrap(),
            vec![created.clone()]
        );

        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.geometry(), created.geometry);
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), vec![0x11; 4096]);
        assert_eq!(
            owner.list_volume_snapshots().unwrap(),
            vec![created.clone()]
        );

        let mut owner = owner;
        assert_eq!(
            owner
                .destroy_volume_snapshot("vol@before")
                .unwrap()
                .snapshot,
            created
        );
        let mut owner = reopen(owner);
        assert!(owner.list_volume_snapshots().unwrap().is_empty());
        assert!(matches!(
            owner.restore_volume_snapshot("vol@before"),
            Err(PoolRuntimeError::Catalog(CatalogError::NotFound))
        ));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn volume_rollback_and_clone_refuse_an_unreadable_captured_map_root() {
        use std::os::unix::fs::FileExt;

        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 11);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x11; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let saved_map = volume.root.map_root.unwrap();
        drop(volume);
        owner.create_volume_snapshot("vol@saved").unwrap();

        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x22; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        assert_ne!(volume.root.map_root, Some(saved_map));
        let current = volume.committed_reference;
        drop(volume);
        let clone = owner
            .check_volume_clone_creation("copy", "vol@saved")
            .unwrap();
        let generation = owner.generation();
        let frontier = owner.pool.raw_member_next_records();
        let offset = owner
            .pool
            .raw_primary_store()
            .location_of(saved_map.object_key)
            .unwrap()
            .payload_offset;
        let member = dir.path().join("device.img");
        let raw = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&member)
            .unwrap();
        let mut original = [0];
        raw.read_exact_at(&mut original, offset).unwrap();
        raw.write_all_at(&[original[0] ^ 1], offset).unwrap();
        raw.sync_all().unwrap();

        let integrity_error = owner
            .check_volume_snapshot_rollback("vol@saved")
            .expect_err("offline rollback preflight admitted the unreadable map")
            .to_string();
        let attempted = owner.restore_volume_snapshot("vol@saved");
        let clone_inspected = owner
            .check_volume_clone_creation("copy", "vol@saved")
            .map(drop);
        let clone_attempted = owner.create_admitted_volume_clone("copy", "vol@saved", clone);
        raw.write_all_at(&original, offset).unwrap();
        raw.sync_all().unwrap();
        assert_eq!(
            clone_inspected
                .expect_err("offline clone preflight admitted the unreadable map")
                .to_string(),
            integrity_error,
        );
        assert_eq!(
            clone_attempted
                .expect_err("clone selected the unreadable map")
                .to_string(),
            integrity_error,
        );
        assert_eq!(
            attempted.expect_err("live rollback selected the unreadable map").to_string(),
            integrity_error,
        );
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.dataset_root(id), Some(current));
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert!(!owner.dataset_catalog().contains("copy"));
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x22; 4096]);
        drop(volume);

        owner.check_volume_snapshot_rollback("vol@saved").unwrap();
        owner.restore_offline_volume_snapshot("vol@saved").unwrap();
        let clone = owner
            .check_volume_clone_creation("copy", "vol@saved")
            .unwrap();
        owner
            .create_admitted_volume_clone("copy", "vol@saved", clone)
            .unwrap();
        let owner = reopen(owner);
        for path in ["vol", "copy"] {
            let volume = owner.open_volume(path).unwrap();
            assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x11; 4096]);
        }
    }

    #[test]
    fn mirrored_rollback_preserves_sibling_write_and_reopens_the_saved_map() {
        let dir = tempfile::tempdir().unwrap();
        let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
        for (image, size) in images.iter().zip([16, 20]) {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                .set_len(size << 20).unwrap();
        }
        let mut owner = PoolRuntime::open_block_devices(
            dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        ).unwrap();
        assert!(owner.pool().has_complete_raw_protection_mirror());
        let source_id = create_volume(&mut owner, "source", 11);
        create_volume(&mut owner, "sibling", 12);
        let saved = [0x31; 4096];
        let later = [0x42; 4096];
        let sibling = [0x53; 4096];

        let mut source = owner.open_volume("source").unwrap();
        source.write_blocks(&owner, 0, &saved).unwrap();
        source.flush(&mut owner).unwrap();
        let snapshot = owner.create_volume_snapshot("source@saved").unwrap();
        owner.create_volume_clone("clone", "source@saved").unwrap();
        let mut source = owner.open_volume("source").unwrap();
        source.write_blocks(&owner, 0, &later).unwrap();
        source.flush(&mut owner).unwrap();

        let mut held = owner.open_volume("sibling").unwrap();
        held.write_blocks(&owner, 0, &sibling).unwrap();
        let admitted = owner.pending_payload.total();
        assert!(admitted > 0);
        let before = owner.dataset_root(source_id).unwrap();
        let generation = owner.generation();
        let births = owner.pool().raw_member_next_records();
        let available = owner.pool().pool_stats().available_bytes;
        owner.pool_mut().set_low_watermark_bytes(available - 2 * admitted);

        let refused = owner.restore_volume_snapshot("source@saved");
        assert_eq!(owner.pool().raw_member_next_records(), births, "{refused:?}");
        assert!(matches!(refused, Err(PoolRuntimeError::Store(StoreError::NoSpace))));
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.dataset_root(source_id).unwrap(), before);
        assert_eq!(owner.pending_payload.total(), admitted);
        assert!(!owner.publication_requires_reopen());

        owner.pool_mut().set_low_watermark_bytes(0);
        owner.restore_volume_snapshot("source@saved").unwrap();
        assert_eq!(source.read_blocks(&owner, 0, 1).unwrap(), later);
        held.flush(&mut owner).unwrap();
        drop(held);
        drop(source);
        let owner = reopen(owner);
        assert_eq!(owner.list_volume_snapshots().unwrap(), vec![snapshot]);
        for (path, expected) in [("source", saved), ("clone", saved), ("sibling", sibling)] {
            assert_eq!(owner.open_volume(path).unwrap().read_blocks(&owner, 0, 1).unwrap(), expected);
        }
    }

    #[test]
    fn canonical_retention_keeps_current_and_snapshotted_volume_graphs() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 44);
        let snapshot_bytes = vec![0x44; 4096];
        let current_bytes = vec![0x55; 4096];

        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &snapshot_bytes).unwrap();
        volume.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("vol@before").unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &current_bytes).unwrap();
        volume.flush(&mut owner).unwrap();

        let protected = owner.canonical_root_object_keys().unwrap();
        let before = owner.physical_capacity().unwrap();
        let report = owner.pool_mut().compact_retaining(&protected, &[]).unwrap();
        assert!(report.retired_segments.is_empty());
        assert_eq!(report.copied_protected_objects, 0);
        let after = owner.physical_capacity().unwrap();
        assert_eq!(after.total_bytes, before.total_bytes);
        assert_eq!(after.used_bytes, before.used_bytes);
        assert_eq!(after.object_count, before.object_count);
        assert!(report.raw_checkpoint_bytes > 0);
        assert!(after.available_bytes + report.raw_checkpoint_bytes <= before.available_bytes);
        assert_eq!(
            owner
                .open_volume("vol")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            current_bytes
        );

        owner.restore_volume_snapshot("vol@before").unwrap();
        assert_eq!(
            owner
                .open_volume("vol")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            snapshot_bytes
        );
    }

    #[test]
    fn offline_volume_snapshot_create_requires_the_admitted_source_identity() {
        let dir = tempfile::tempdir().unwrap();
        let inspect = || {
            PoolRuntime::open_block_devices_read_only(
                dir.path(),
                &[dir.path().join("device.img")],
                "tank",
                PoolRedundancyPolicy::default(),
                &StoreOptions::default(),
            )
            .unwrap()
        };
        let mut owner = runtime(dir.path());
        let original = create_volume(&mut owner, "vol", 13);
        let initial_reference = owner.dataset_root(original).unwrap();
        drop(owner);
        let admitted = inspect().check_volume_snapshot_create("vol@saved").unwrap();
        assert_eq!(admitted, original);

        // A newer selected root of the same volume remains an eligible source.
        let mut owner = runtime(dir.path());
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x51; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        drop(volume);
        let recovered = owner.dataset_root(original).unwrap();
        assert_ne!(initial_reference, recovered);
        let saved = owner.create_admitted_volume_snapshot("vol@saved", admitted).unwrap();
        drop(owner);
        let reopened = inspect();
        assert_eq!(reopened.load_snapshot_root(saved.snapshot_id).unwrap().source_reference, recovered);
        let admitted = reopened.check_volume_snapshot_create("vol@new").unwrap();
        drop(reopened);

        // A different volume with the same name must not receive the snapshot.
        let mut owner = runtime(dir.path());
        assert_eq!(owner.rename_dataset("vol", "original").unwrap(), original);
        let replacement = create_volume(&mut owner, "vol", 14);
        let generation = owner.generation();
        assert!(matches!(
            owner.create_admitted_volume_snapshot("vol@new", admitted),
            Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source changed identity during writable recovery"
            ))
        ), "snapshot creation used a different volume");
        drop(owner);
        let reopened = inspect();
        assert_eq!(reopened.generation(), generation);
        assert!(!reopened.dataset_catalog().contains("vol@new"));
        assert_eq!(reopened.volume_snapshot_summary_at("original@saved").unwrap().source_dataset_id, original);
        let admitted = reopened.check_volume_snapshot_create("vol@new").unwrap();
        assert_eq!(admitted, replacement);
        drop(reopened);
        let created = runtime(dir.path()).create_admitted_volume_snapshot("vol@new", admitted).unwrap();
        assert_eq!(inspect().volume_snapshot_summary_at("vol@new").unwrap(), created);
        assert_eq!(created.source_dataset_id, replacement);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn volume_snapshot_lifecycle_refuses_an_unreadable_source_map() {
        use std::os::unix::fs::FileExt;

        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 11);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[0x35; 4096]).unwrap();
        volume.flush(&mut owner).unwrap();
        let map = volume.root.map_root.unwrap();
        let level = volume.geometry().map_level();
        let source_root = volume.committed_reference;
        drop(volume);
        let generation = owner.generation();
        let frontier = owner.pool.raw_member_next_records();
        let admitted = owner.check_volume_snapshot_create("vol@saved").unwrap();
        let offset = owner
            .pool
            .raw_primary_store()
            .location_of(map.object_key)
            .unwrap()
            .payload_offset;
        let member = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.path().join("device.img"))
            .unwrap();
        let mut byte = [0];
        member.read_exact_at(&mut byte, offset).unwrap();
        member.write_all_at(&[byte[0] ^ 1], offset).unwrap();
        member.sync_all().unwrap();

        let map_error = load_volume_map_node(&owner.pool, map, level)
            .err()
            .expect("damaged source map must fail authentication")
            .to_string();
        let inspected = owner.check_volume_snapshot_create("vol@saved");
        let attempted = owner.create_admitted_volume_snapshot("vol@saved", admitted);
        member.write_all_at(&byte, offset).unwrap();
        member.sync_all().unwrap();
        assert_eq!(
            inspected
                .expect_err("snapshot preflight admitted an unreadable source map")
                .to_string(),
            map_error,
        );
        assert_eq!(
            attempted
                .expect_err("snapshot publication admitted an unreadable source map")
                .to_string(),
            map_error,
        );
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.dataset_root(id), Some(source_root));
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert!(!owner.dataset_catalog().contains("vol@saved"));

        let snapshot = owner.create_volume_snapshot("vol@saved").unwrap();
        let mut owner = reopen(owner);
        let retained = owner.load_snapshot_root(snapshot.snapshot_id).unwrap();
        assert_eq!(retained.source_reference, source_root);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x35; 4096]);
        drop(volume);

        let admitted = owner.check_volume_snapshot_destroy("vol@saved").unwrap();
        let snapshot_reference = owner.dataset_root(snapshot.snapshot_id).unwrap();
        let generation = owner.generation();
        let frontier = owner.pool.raw_member_next_records();
        member.write_all_at(&[byte[0] ^ 1], offset).unwrap();
        member.sync_all().unwrap();
        let inspected = owner.check_volume_snapshot_destroy("vol@saved");
        let attempted = owner.destroy_admitted_volume_snapshot("vol@saved", admitted);
        member.write_all_at(&byte, offset).unwrap();
        member.sync_all().unwrap();
        assert_eq!(
            inspected
                .expect_err("destroy preflight admitted an unreadable retained map")
                .to_string(),
            map_error,
        );
        assert_eq!(
            attempted
                .expect_err("snapshot deletion admitted an unreadable retained map")
                .to_string(),
            map_error,
        );
        assert_eq!(owner.generation(), generation);
        assert_eq!(
            owner.dataset_root(snapshot.snapshot_id),
            Some(snapshot_reference)
        );
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert!(owner.dataset_catalog().contains("vol@saved"));

        let admitted = owner.check_volume_snapshot_destroy("vol@saved").unwrap();
        owner
            .destroy_admitted_volume_snapshot("vol@saved", admitted)
            .unwrap();
        let owner = reopen(owner);
        assert!(!owner.dataset_catalog().contains("vol@saved"));
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [0x35; 4096]);
    }

    #[test]
    fn volume_snapshot_generation_is_monotonic_and_volume_destroy_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 12);
        let first = owner.create_volume_snapshot("vol@first").unwrap();
        let second = owner.create_volume_snapshot("vol@second").unwrap();
        assert_eq!(first.snapshot_generation, 1);
        assert_eq!(second.snapshot_generation, 2);
        assert!(second.source_generation > first.source_generation);
        assert!(matches!(
            owner.destroy_volume("vol"),
            Err(PoolRuntimeError::InvalidVolume(
                "volume has snapshots; destroy them before destroying the volume"
            ))
        ));

        let owner = reopen(owner);
        assert_eq!(
            owner
                .list_volume_snapshots()
                .unwrap()
                .into_iter()
                .map(|snapshot| snapshot.path)
                .collect::<Vec<_>>(),
            vec!["vol@first", "vol@second"]
        );
    }

    #[test]
    fn volume_snapshot_refuses_invalid_targets_types_noop_and_reopen_fence() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 13);
        assert!(matches!(
            owner.create_volume_snapshot("vol"),
            Err(PoolRuntimeError::InvalidSnapshot(
                "target must use <dataset>@<snapshot> form"
            ))
        ));
        assert!(matches!(
            owner.create_volume_snapshot("vol@snap@nested"),
            Err(PoolRuntimeError::InvalidSnapshot(
                "target must name one source dataset and one snapshot"
            ))
        ));
        owner
            .create_dataset_with_root(
                "filesystem",
                DatasetId::from_bytes([14; 16]),
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"filesystem-root",
            )
            .unwrap();
        assert!(matches!(
            owner.create_volume_snapshot("filesystem@snap"),
            Err(PoolRuntimeError::WrongRootType {
                expected: DatasetRootKind::Volume,
                actual: DatasetRootKind::Filesystem,
                ..
            })
        ));

        owner.create_volume_snapshot("vol@snap").unwrap();
        assert!(matches!(
            owner.restore_volume_snapshot("vol@snap"),
            Err(PoolRuntimeError::InvalidSnapshot(
                "restore target already matches the captured volume state"
            ))
        ));
        owner.pending_payload.fence();
        assert!(matches!(
            owner.create_volume_snapshot("vol@fenced"),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert!(matches!(
            owner.restore_volume_snapshot("vol@snap"),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
        assert!(matches!(
            owner.destroy_volume_snapshot("vol@snap"),
            Err(PoolRuntimeError::PublicationRequiresReopen)
        ));
    }

    #[test]
    fn volume_snapshot_root_checksum_and_source_type_are_validated() {
        let root = SnapshotRoot {
            snapshot_generation: 1,
            source_reference: DatasetRootRef {
                dataset_id: DatasetId::from_bytes([15; 16]),
                kind: DatasetRootKind::Volume,
                object_key: ObjectKey::from_bytes32([16; 32]),
                digest: [17; 32],
                semantic_generation: 2,
            },
        };
        let mut bytes = root.encode();
        bytes[18] ^= 0x80;
        assert!(matches!(
            decode_snapshot_root(&bytes),
            Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot-root checksum mismatch"
            ))
        ));

        let mut bytes = root.encode();
        let kind_offset = 8 + 2 + 8 + 16;
        bytes[kind_offset] = DatasetRootKind::Snapshot as u8;
        let payload_len = bytes.len() - CHECKSUM_LEN;
        let digest = blake3::hash(&bytes[..payload_len]);
        bytes[payload_len..].copy_from_slice(digest.as_bytes());
        assert!(matches!(
            decode_snapshot_root(&bytes),
            Err(PoolRuntimeError::InvalidSnapshot(
                "invalid snapshot-root generation or source type"
            ))
        ));
    }

    #[test]
    fn grant_selection_leaves_append_room_for_the_new_floor() {
        for copies in [1_u8, 2] {
            for coupled in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let images: Vec<_> = (0..copies).map(|i| {
                    let path = dir.path().join(format!("member-{i}"));
                    OpenOptions::new().create_new(true).write(true).open(&path).unwrap()
                        .set_len((16 + u64::from(i)) << 20).unwrap();
                    path
                }).collect();
                let policy = PoolRedundancyPolicy::Replicated { copies };
                let mut owner = PoolRuntime::open_block_devices(dir.path(), &images, "tank", policy, &StoreOptions::default()).unwrap();
                // Both copies need the whole workspace, not a sum of their tails.
                for (unwritten, workspace) in [(0, 0), (4096, 4096), (16 << 20, 8 << 20)] {
                    assert_eq!(owner.pool.file_conversion_workspace(unwritten), workspace);
                }
                let id = ROOT_DATASET_ID;
                owner.create_dataset_with_root("root", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
                    SyncGuarantee::Local, 1, b"prior").unwrap();
                let floor = owner.independent_file_grant_floor(4096).unwrap();
                let free = owner.physical_capacity().unwrap().available_bytes;
                let mut writer = owner.payload_claim();
                writer.replace(&owner, free - floor, free - floor).unwrap();
                owner.check_unwritten_growth(id, 0, 4096, std::iter::empty()).unwrap();
                let generation = owner.generation();
                let births = owner.pool.raw_member_next_records();
                let update = DatasetRootUpdate { dataset_id: id, kind: DatasetRootKind::Filesystem, semantic_generation: 2,
                    bytes: &[0x63; 2048], unwritten_bytes: 4096 };
                let transaction = coupled.then_some(&[][..]);
                let result = owner.publish_metadata_with_roots_and_reclaim(&[update], None, transaction);
                assert!(matches!(result,Err(PoolRuntimeError::Store(StoreError::NoSpace))), "copies={copies} coupled={coupled}: {result:?}");
                assert_eq!(owner.generation(), generation);
                assert_eq!(owner.pool.raw_member_next_records(), births);
                assert!(!owner.publication_requires_reopen());
                assert_eq!(writer.reserved_bytes(),free-floor);
                assert_eq!(owner.filesystem_reserved_bytes(id),0);
                assert_eq!(owner.load_dataset_root(id, DatasetRootKind::Filesystem).unwrap(),b"prior");
                drop(writer);
                owner.publish_metadata_with_roots_and_reclaim(&[update], None, transaction).unwrap();
                drop(owner);
                let owner=PoolRuntime::open_block_devices_read_only(dir.path(), &images,"tank",policy,&StoreOptions::default()).unwrap();
                assert_eq!(owner.filesystem_reserved_bytes(id),4096);
                assert_eq!(owner.load_dataset_root(id, DatasetRootKind::Filesystem).unwrap(),update.bytes);
            }
        }
    }

    #[test]
    fn independent_file_claim_cannot_spend_one_conversion_window() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        assert!(owner.can_protect_ordinary_root());
        const GRANT: u64 = 2 << 20;
        let grant = owner.file_append_floor(GRANT).unwrap();
        let batch = owner.file_append_floor(1 << 20).unwrap();
        let closure = tidefs_local_object_store::pool::MAX_SHARED_PREPARE_BYTES;
        let dataset = ROOT_DATASET_ID;
        owner.root.file_reservations.set(dataset, GRANT).unwrap();
        let credit = owner.physical_capacity().unwrap().available_bytes;
        let mut claim = owner.payload_claim();
        let admitted = credit - grant - batch - 2 * closure;
        let before = owner.pool.raw_member_next_records();
        claim.replace_filesystem(&owner, dataset, GRANT, std::iter::empty(), admitted, true).unwrap();
        assert!(matches!(claim.replace_filesystem(&owner, dataset, GRANT, std::iter::empty(), admitted + 1, true),
            Err(PoolRuntimeError::PhysicalNoSpace { requested_bytes: 1, available_bytes: 0 })));
        assert_eq!(claim.reserved_bytes(), admitted);
        assert_eq!(owner.pool.raw_member_next_records(), before);
        assert_eq!(owner.filesystem_reserved_bytes(dataset), GRANT);
    }

    #[test]
    fn file_claim_cannot_spend_selected_or_dirty_peer_grants() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let writer = DatasetId::from_bytes([31; 16]);
        let peer = DatasetId::from_bytes([32; 16]);
        let parked = DatasetId::from_bytes([33; 16]);
        let page = 4096;
        let credit = owner.physical_capacity().unwrap().available_bytes;
        owner.root.file_reservations.set(writer, page).unwrap();
        owner.root.file_reservations.set(peer, page).unwrap();
        let mut claim = owner.payload_claim();
        // A dirty release cannot cancel the selected peer, and the parked
        // grant's unpublished growth and the unrelated inode in the active
        // dataset must also be covered.
        let dirty = [(peer, 0), (parked, 2 * page)];
        let local_floor = page;
        let fits = credit - 4 * owner.pool.data_object_append_cost(page).unwrap();
        let frontiers = owner.pool.raw_member_next_records();
        claim.replace_filesystem(&owner, writer, local_floor, dirty.into_iter(), fits - 17, false).unwrap();
        assert!(matches!(claim.replace_filesystem(&owner, writer, local_floor, dirty.into_iter(), fits + 1, false),
            Err(PoolRuntimeError::PhysicalNoSpace { requested_bytes: 18, available_bytes: 17 })));
        assert_eq!(claim.reserved_bytes(), fits - 17);
        claim.replace_filesystem(&owner, writer, local_floor, dirty.into_iter(), fits, false).unwrap();
        assert!(matches!(claim.replace_filesystem(&owner, writer, local_floor, dirty.into_iter(), fits + 1, false),
            Err(PoolRuntimeError::PhysicalNoSpace { requested_bytes: 1, available_bytes: 0 })));
        assert_eq!(claim.reserved_bytes(), fits);
        assert_eq!(owner.pool.raw_member_next_records(), frontiers);
        // Releasing a previously admitted claim requires no new free space.
        claim.replace_filesystem(&owner, writer, u64::MAX, [(parked, u64::MAX)].into_iter(), 0, false).unwrap();
        assert_eq!(owner.physical_capacity().unwrap().available_bytes, credit);
    }

    fn stage_credit() -> ReplacementCommitCredit {
        ReplacementCommitCredit {
            read: ReplacementReadCredit { reads: 512, bytes: 16 << 20 },
            writes: 4, write_bytes: 8 << 20, data_barriers: 4,
        }
    }

    #[test]
    fn serial_replacement_staging_preserves_foreground_credit() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([31; 16]);
        owner.create_dataset_with_root(
            "filesystem", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
            SyncGuarantee::Local, 1, b"source semantic root",
        ).unwrap();
        let selected_reservation = 4096;
        owner.publish_metadata_with_roots(&[DatasetRootUpdate {
            dataset_id: id, kind: DatasetRootKind::Filesystem, semantic_generation: 2,
            bytes: b"reserved semantic root", unwritten_bytes: selected_reservation,
        }]).unwrap();
        let captured = owner.capture_filesystem_root_replacement(id).unwrap();
        let old = owner.dataset_root(id).unwrap();
        let chunk = ObjectKey::from_name(b"rebake staging fixture chunk");
        let parent = ObjectKey::from_name(b"rebake staging fixture parent");
        let entries = [(chunk, b"body".as_slice()), (parent, b"parent".as_slice())];
        // Separately the selected reservation or the foreground claim would
        // fit. Together they leave no space for even this small batch.
        let mut writer = owner.payload_claim();
        let available = owner.physical_capacity().unwrap().available_bytes;
        let foreground = available - selected_reservation;
        writer.replace(&owner, foreground, foreground).unwrap();
        let frontiers = owner.pool.raw_member_next_records();
        assert!(matches!(owner.stage_filesystem_replacement_dependencies(&captured, &entries, &mut stage_credit()),
            Err(PoolRuntimeError::Store(StoreError::NoSpace))));
        assert_eq!(owner.pool.raw_member_next_records(), frontiers);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert_eq!(writer.reserved_bytes(), foreground);
        assert_eq!(owner.filesystem_reserved_bytes(id), selected_reservation);
        for (key, _) in &entries {
            assert!(owner.pool.get_with_current_receipt(DeviceIoClass::Data, *key).unwrap().is_none());
        }
        drop(writer);
        let receipts = owner.stage_filesystem_replacement_dependencies(&captured, &entries, &mut stage_credit()).unwrap().unwrap();
        assert_eq!(receipts.len(), entries.len());
        let frontier_after_staging = owner.pool.raw_member_next_records();
        assert_eq!(owner.stage_filesystem_replacement_dependencies(&captured, &entries, &mut stage_credit()).unwrap(), Some(receipts.clone()));
        assert_eq!(owner.pool.raw_member_next_records(), frontier_after_staging);
        let mut owner = reopen(owner);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert_eq!(owner.filesystem_reserved_bytes(id), selected_reservation);
        assert!(owner.stage_filesystem_replacement_dependencies(&captured, &entries, &mut stage_credit()).unwrap().is_none());
        for ((key, bytes), receipt) in entries.into_iter().zip(receipts) {
            assert_eq!(owner.pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap(),
                Some((bytes.to_vec(), receipt)));
        }
    }

    #[test]
    fn replacement_capture_refuses_a_reissued_canonical_receipt_until_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([32; 16]);
        owner.create_dataset_with_root(
            "filesystem", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
            SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let old = owner.dataset_root(id).unwrap();
        let capture_without_io = |owner: &PoolRuntime| {
            let reads = owner.pool.stats().total_read_ops;
            let encodes = POOL_ROOT_ENCODINGS.get();
            let result = owner.capture_filesystem_root_replacement(id);
            assert_eq!(owner.pool.stats().total_read_ops, reads);
            assert_eq!(POOL_ROOT_ENCODINGS.get(), encodes);
            result
        };
        let capture = capture_without_io(&owner).unwrap();
        let key = canonical_pool_root_key();
        let (bytes, old_receipt) = owner.pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
        let (_, new_receipt) = owner.pool.put_with_receipt(DeviceIoClass::Data, key, &bytes).unwrap();
        owner.pool.sync_all().unwrap();
        assert_ne!(new_receipt.generation, old_receipt.generation);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert!(capture_without_io(&owner).is_err());
        let reads = owner.pool.stats().total_read_ops;
        let frontier = owner.pool.raw_member_next_records();
        let leaf = (ObjectKey::from_name(b"replacement after canonical rebirth"), b"leaf".as_slice());
        let parent = ObjectKey::from_name(b"dependent on replacement after canonical rebirth");
        assert!(owner.stage_filesystem_replacement_with_parent(&capture, leaf, parent, &mut stage_credit(), |_| {
            panic!("a displaced capture must not encode a parent")
        }).unwrap().is_none());
        assert_eq!(owner.pool.stats().total_read_ops, reads);
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        let owner = reopen(owner);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert!(owner.filesystem_replacement_source(&capture).is_none());
        assert!(capture_without_io(&owner).is_ok());
    }

    #[test]
    fn protected_dependent_replacement_preserves_foreground_credit() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([31; 16]);
        owner.create_dataset_with_root(
            "filesystem", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
            SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let reservation = 4096;
        owner.publish_metadata_with_roots(&[DatasetRootUpdate {
            dataset_id: id, kind: DatasetRootKind::Filesystem, semantic_generation: 2,
            bytes: b"reserved predecessor", unwritten_bytes: reservation,
        }]).unwrap();
        let capture = owner.capture_filesystem_root_replacement(id).unwrap();
        let old = owner.dataset_root(id).unwrap();
        let leaf = (ObjectKey::from_name(b"protected replacement leaf"), b"leaf".as_slice());
        let parent = ObjectKey::from_name(b"protected replacement parent");
        let encode = |input: tidefs_local_object_store::pool::PrepublicationLeaf| {
            assert_eq!(input.checksum, tidefs_local_object_store::checksum64(leaf.1));
            input.generation.to_le_bytes().to_vec()
        };
        let mut writer = owner.payload_claim();
        let foreground = owner.physical_capacity().unwrap().available_bytes - reservation;
        writer.replace(&owner, foreground, foreground).unwrap();
        let before = owner.pool.raw_member_next_records();
        assert!(matches!(owner.stage_filesystem_replacement_with_parent(&capture, leaf, parent, &mut stage_credit(), encode),
            Err(PoolRuntimeError::Store(StoreError::NoSpace))));
        assert_eq!(owner.pool.raw_member_next_records(), before);
        assert_eq!(writer.reserved_bytes(), foreground);
        assert_eq!(owner.filesystem_reserved_bytes(id), reservation);
        for key in [leaf.0, parent] {
            assert!(owner.pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().is_none());
        }
        drop(writer);
        assert!(matches!(owner.stage_filesystem_replacement_with_parent(&capture, leaf, parent, &mut stage_credit(), |_| {
            vec![0; Pool::MAX_REPLACEMENT_STAGING_PAYLOAD_BYTES]
        }), Err(PoolRuntimeError::Store(StoreError::InvalidOptions {
            reason: "dependent replacement payloads do not fit one staging batch",
        }))));
        assert_eq!(owner.pool.raw_member_next_records(), before);
        let receipts = owner.stage_filesystem_replacement_with_parent(&capture, leaf, parent, &mut stage_credit(), encode).unwrap().unwrap();
        assert_eq!(receipts.len(), 2);
        let staged = owner.pool.raw_member_next_records();
        assert_eq!(owner.stage_filesystem_replacement_with_parent(&capture, leaf, parent, &mut stage_credit(), encode).unwrap(), Some(receipts.clone()));
        assert_eq!(owner.pool.raw_member_next_records(), staged);
        let mut owner = reopen(owner);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert_eq!(owner.filesystem_reserved_bytes(id), reservation);
        assert_eq!(owner.stage_filesystem_replacement_with_parent(&capture, leaf, parent, &mut stage_credit(), |_| panic!("foreign capture encoded" )).unwrap(), None);
        assert_eq!(owner.pool.get_with_current_receipt(DeviceIoClass::Data, leaf.0).unwrap(), Some((leaf.1.to_vec(), receipts[0].clone())));
        assert_eq!(owner.pool.get_with_current_receipt(DeviceIoClass::Data, parent).unwrap(), Some((receipts[0].generation.to_le_bytes().to_vec(), receipts[1].clone())));
    }

    fn publish_serial_fixture(
        owner: &mut PoolRuntime,
        captured: &FilesystemRootReplacement,
        staged: &StagedFilesystemReplacement,
    ) -> Result<FilesystemReplacementOutcome> {
        let mut reserve = owner.quote_filesystem_replacement_read(captured, staged).unwrap_or_default();
        owner.publish_filesystem_root_replacement(captured, staged, &mut reserve)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn serial_replacement_refuses_shadowed_staged_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([31; 16]);
        owner.create_dataset_with_root(
            "filesystem", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
            SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let old = owner.dataset_root(id).unwrap();
        let captured = owner.capture_filesystem_root_replacement(id).unwrap();
        let key = ObjectKey::from_name(b"staged transaction metadata");
        let metadata = [(key, b"required metadata".as_slice())];
        let stage = |owner: &mut PoolRuntime| {
            owner.stage_filesystem_replacement_root(&captured, 2, b"successor", &metadata, &mut stage_credit())
        };
        let staged = stage(&mut owner).unwrap().unwrap();
        let typed_root = staged.reference();
        let strict = |owner: &PoolRuntime, key| {
            owner.pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap()
        };
        let root_before = strict(&owner, typed_root.object_key);
        let metadata_before = strict(&owner, key);
        owner.pool.raw_primary_store_mut().put(key, b"unselected bytes").unwrap();
        assert_eq!(strict(&owner, typed_root.object_key), root_before);
        assert_eq!(strict(&owner, key), metadata_before);
        let frontier = owner.pool.raw_member_next_records();
        assert_eq!(publish_serial_fixture(&mut owner, &captured, &staged).unwrap(),
            FilesystemReplacementOutcome::EvidenceChanged);
        assert!(stage(&mut owner).unwrap().is_none());
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert!(!owner.publication_requires_reopen());
        let config = owner.pool.config().clone();
        drop(owner);
        let pool = Pool::open_read_only_existing(config, PoolProperties::default(), &StoreOptions::default())
            .unwrap();
        let recovered = PoolRuntime::open(pool).unwrap();
        assert_eq!(recovered.dataset_root(id), Some(old));
        assert_eq!(recovered.load_root_reference(old).unwrap(), b"predecessor");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn serial_replacement_refuses_damage_after_protected_root_staging() {
        use std::os::unix::fs::FileExt;

        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([31; 16]);
        let previous = b"selected predecessor root";
        let replacement_bytes = vec![0x73; 2048];
        owner
            .create_dataset_with_root(
                "filesystem",
                id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                previous,
            )
            .unwrap();
        let old = owner.dataset_root(id).unwrap();
        let captured = owner.capture_filesystem_root_replacement(id).unwrap();
        let metadata = ObjectKey::from_name(b"protected replacement transaction fixture");
        let staged = owner
            .stage_filesystem_replacement_root(
                &captured,
                2,
                &replacement_bytes,
                &[(metadata, b"transaction dependency")],
                &mut stage_credit(),
            )
            .unwrap()
            .unwrap();
        let key = staged.reference().object_key;
        let location = owner.pool.raw_primary_store().location_of(key).unwrap();
        let config = owner.pool.config().clone();
        let member = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&config.devices[0].path)
            .unwrap();
        let mut first = [0];
        member.read_exact_at(&mut first, location.payload_offset).unwrap();
        assert_eq!(first[0], replacement_bytes[0]);
        // Damage only the staged payload, while preserving the separately
        // stored receipt and the selected canonical root.
        member.write_all_at(&[first[0] ^ 1], location.payload_offset).unwrap();
        member.sync_all().unwrap();
        assert_eq!(
            owner.pool.placement_receipt_for_key(DeviceIoClass::Data, key).unwrap(),
            Some(staged.receipt.clone()),
        );
        let frontier = owner.pool.raw_member_next_records();
        let prior_generation = owner.root.generation;
        let guid = *frontier.keys().next().unwrap();
        let read_ops = |owner: &PoolRuntime| owner.pool.member_observations(&guid).unwrap().store.read_ops;
        let reads_before = read_ops(&owner);
        let exact = owner.quote_filesystem_replacement_read(&captured, &staged).unwrap();
        assert_eq!(exact.reads, 4, "two small receipts and one split body");
        assert!(exact.bytes > replacement_bytes.len() as u64);
        assert_eq!(read_ops(&owner), reads_before);
        for short in [
            ReplacementReadCredit { reads: exact.reads - 1, ..exact },
            ReplacementReadCredit { bytes: exact.bytes - 1, ..exact },
        ] {
            let mut reserve = short;
            assert_eq!(owner.publish_filesystem_root_replacement(&captured, &staged, &mut reserve).unwrap(),
                FilesystemReplacementOutcome::FinalReadNotFunded);
            assert_eq!(reserve, short);
            assert_eq!(read_ops(&owner), reads_before);
        }
        let mut reserve = exact;
        assert!(matches!(
            owner.publish_filesystem_root_replacement(&captured, &staged, &mut reserve),
            Err(PoolRuntimeError::Store(_)),
        ));
        assert_eq!(reserve, ReplacementReadCredit::default());
        assert_eq!(read_ops(&owner), reads_before + 2, "failed body had no final receipt read");
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert_eq!(owner.root.generation, prior_generation);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert!(!owner.publication_requires_reopen());
        drop(member);
        drop(owner);

        let pool = Pool::open_read_only_existing(
            config,
            PoolProperties::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        let recovered = PoolRuntime::open(pool).unwrap();
        assert_eq!(recovered.root.generation, prior_generation);
        assert_eq!(recovered.dataset_root(id), Some(old));
        assert_eq!(recovered.load_dataset_root(id, DatasetRootKind::Filesystem).unwrap(), previous);
    }

    #[test]
    fn serial_filesystem_replacement_uses_selected_receipts_and_foreground_credit() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = match std::env::var_os("TIDEFS_TEST_REBAKE_RUNTIME_MEMBER") {
            #[cfg(target_os = "linux")]
            Some(path) => {
                use std::os::unix::fs::FileTypeExt;
                let path = PathBuf::from(path);
                assert!(path.metadata().unwrap().file_type().is_block_device());
                PoolRuntime::open_block_devices(
                    dir.path(), &[path], "tank", PoolRedundancyPolicy::default(), &StoreOptions::default(),
                ).unwrap()
            }
            _ => runtime(dir.path()),
        };
        let id = DatasetId::from_bytes([31; 16]);
        owner
            .create_dataset_with_root(
                "filesystem",
                id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"source semantic root",
            )
            .unwrap();
        let old = owner.dataset_root(id).unwrap();
        let snapshot_id = DatasetId::from_bytes([32; 16]);
        let snapshot = SnapshotRoot::new(1, old).unwrap();
        owner
            .create_dataset_with_root(
                "filesystem@old",
                snapshot_id,
                DatasetType::Snapshot,
                Vec::new(),
                DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS),
                SyncGuarantee::Local,
                1,
                &snapshot.encode(),
            )
            .unwrap();
        use FilesystemReplacementOutcome::*;

        let metadata = [(ObjectKey::from_name(b"rebake transaction"), b"transaction".as_slice())];
        let bytes = b"replacement semantic root";
        let stage = |owner: &mut PoolRuntime, captured: &FilesystemRootReplacement| {
            owner.stage_filesystem_replacement_root(captured, 2, bytes, &metadata, &mut stage_credit())
                .unwrap().unwrap()
        };
        let stale = owner.capture_filesystem_root_replacement(id).unwrap();
        let stale_stage = stage(&mut owner, &stale);
        let exact = owner.quote_filesystem_replacement_read(&stale, &stale_stage).unwrap();
        let sibling_id = create_volume(&mut owner, "volume", 33);
        let sibling = owner.dataset_root(sibling_id).unwrap();
        let captured = owner.capture_filesystem_root_replacement(id).unwrap();
        let mut staged = stage(&mut owner, &captured);
        let next = staged.reference();
        let frontiers = owner.pool.raw_member_next_records();
        let mut reserve = exact;
        let reads_before = owner.pool.stats().total_read_ops;
        assert_eq!(owner.publish_filesystem_root_replacement(&stale, &stale_stage, &mut reserve).unwrap(),
            StaleCapture);
        assert_eq!(reserve, exact);
        assert_eq!(owner.pool.stats().total_read_ops, reads_before);
        let other_attempt = owner.capture_filesystem_root_replacement(id).unwrap();
        let reads_before = owner.pool.stats().total_read_ops;
        assert_eq!(owner.publish_filesystem_root_replacement(&other_attempt, &staged, &mut reserve).unwrap(),
            WrongOwnerOrAttempt);
        assert_eq!(reserve, exact);
        assert_eq!(owner.pool.stats().total_read_ops, reads_before);

        // The birth and length still match, but the first exact read does
        // not match the caller's expected receipt. Spend the whole reserve.
        staged.receipt.payload_digest[0] ^= 1;
        let mut reserve = exact;
        assert_eq!(owner.publish_filesystem_root_replacement(&captured, &staged, &mut reserve).unwrap(),
            FinalReadRejected);
        assert_eq!(owner.pool.stats().total_read_ops, reads_before + 1);
        assert_eq!(reserve, ReplacementReadCredit::default());
        staged.receipt.payload_digest[0] ^= 1;
        assert_eq!(owner.pool.raw_member_next_records(), frontiers);

        // The unreceipted append leaves strict logical reads unchanged,
        // but the indexed birth no longer names the staged record.
        owner.pool.raw_primary_store_mut().put(next.object_key, b"unselected bytes").unwrap();
        assert_eq!(owner.pool.get_with_current_receipt(DeviceIoClass::Data, next.object_key).unwrap(),
            Some((bytes.to_vec(), staged.receipt.clone())));
        let shadowed = owner.pool.raw_member_next_records();
        assert_eq!(publish_serial_fixture(&mut owner, &captured, &staged).unwrap(), EvidenceChanged);
        assert_eq!(owner.pool.raw_member_next_records(), shadowed);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert!(!owner.publication_requires_reopen());

        // A new logical receipt cannot authorize the old staging result either.
        owner.pool.put(DeviceIoClass::Data, next.object_key, bytes).unwrap();
        let frontiers = owner.pool.raw_member_next_records();
        assert_eq!(publish_serial_fixture(&mut owner, &captured, &staged).unwrap(), EvidenceChanged);
        let staged = stage(&mut owner, &captured);
        assert_eq!(owner.pool.raw_member_next_records(), frontiers);

        let mut sibling_claim = owner.payload_claim();
        let credit = owner.physical_capacity().unwrap().available_bytes;
        sibling_claim.replace(&owner, credit, credit).unwrap();
        assert!(matches!(
            publish_serial_fixture(&mut owner, &captured, &staged),
            Err(PoolRuntimeError::Store(StoreError::NoSpace))
        ));
        assert_eq!(sibling_claim.reserved_bytes(), credit);
        assert_eq!(owner.pool.raw_member_next_records(), frontiers);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert!(!owner.publication_requires_reopen());
        drop(sibling_claim);

        let mut owner = reopen(owner);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert_eq!(publish_serial_fixture(&mut owner, &captured, &staged).unwrap(), WrongOwnerOrAttempt);
        let captured = owner.capture_filesystem_root_replacement(id).unwrap();
        assert_eq!(publish_serial_fixture(&mut owner, &captured, &staged).unwrap(), WrongOwnerOrAttempt);
        let frontier = owner.pool.raw_member_next_records();
        let staged = stage(&mut owner, &captured);
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        let bound = owner.quote_filesystem_replacement_read(&captured, &staged).unwrap();
        let mut final_read = bound;
        let before = owner.pool.stats();
        assert_eq!(
            owner.publish_filesystem_root_replacement(&captured, &staged, &mut final_read).unwrap(),
            ReceiptGenerationNotReserved,
        );
        assert_eq!(final_read, bound);
        let after = owner.pool.stats();
        assert_eq!(after.total_read_ops, before.total_read_ops);
        assert_eq!(after.total_write_ops, before.total_write_ops);
        assert_eq!(owner.pool.raw_member_next_records(), frontier);
        assert_eq!(owner.dataset_root(id), Some(old));
        assert!(!owner.publication_requires_reopen());

        owner.pool.put(DeviceIoClass::Data, ObjectKey::from_name(b"foreground generation reservation"),
            b"ordinary data").unwrap();
        let sizing_calls = POOL_ROOT_ENCODINGS.get();
        assert_eq!(owner.root.member_next_records.len(), owner.pool.raw_member_next_records().len());
        let quoted_len = owner.canonical_root_len;
        #[cfg(feature = "root-sync-fault")]
        {
            owner.fail_next_root_sync_for_test(std::io::Error::other(
                "injected post-publication sync",
            ));
            assert!(matches!(
                publish_serial_fixture(&mut owner, &captured, &staged),
                Err(PoolRuntimeError::PublicationOutcomeUncertain(_))
            ));
            assert!(matches!(
                publish_serial_fixture(&mut owner, &captured, &staged),
                Err(PoolRuntimeError::PublicationRequiresReopen)
            ));
        }
        #[cfg(not(feature = "root-sync-fault"))]
        {
            eprintln!("rebake-runtime: selection begin");
            assert_eq!(publish_serial_fixture(&mut owner, &captured, &staged).unwrap(), Selected);
            eprintln!("rebake-runtime: selection end");
        }

        assert_eq!(POOL_ROOT_ENCODINGS.get() - sizing_calls, 1);
        assert_eq!(owner.canonical_root_len, quoted_len);
        let owner = reopen(owner);
        assert_eq!(owner.canonical_root_len, quoted_len);
        assert_eq!(owner.dataset_root(id), Some(next));
        assert_eq!(
            owner
                .load_dataset_root(id, DatasetRootKind::Filesystem)
                .unwrap(),
            b"replacement semantic root"
        );
        assert_eq!(owner.dataset_root(sibling_id), Some(sibling));
        assert_eq!(owner.load_snapshot_root(snapshot_id).unwrap(), snapshot);
        assert_eq!(
            owner.load_root_reference(old).unwrap(),
            b"source semantic root"
        );
    }

    #[test]
    fn generic_snapshot_root_accepts_filesystem_and_volume_sources() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let filesystem_id = DatasetId::from_bytes([31; 16]);
        owner
            .create_dataset_with_root(
                "filesystem",
                filesystem_id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"filesystem-root",
            )
            .unwrap();
        let filesystem_reference = owner.dataset_root(filesystem_id).unwrap();
        let filesystem_snapshot_id = DatasetId::from_bytes([32; 16]);
        let filesystem_snapshot = SnapshotRoot::new(2, filesystem_reference).unwrap();
        owner
            .create_dataset_with_root(
                "filesystem@before",
                filesystem_snapshot_id,
                DatasetType::Snapshot,
                Vec::new(),
                DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS),
                SyncGuarantee::Local,
                filesystem_snapshot.snapshot_generation,
                &filesystem_snapshot.encode(),
            )
            .unwrap();

        let volume_id = create_volume(&mut owner, "volume", 33);
        let volume_reference = owner.dataset_root(volume_id).unwrap();
        let volume_snapshot_id = DatasetId::from_bytes([34; 16]);
        let volume_snapshot = SnapshotRoot::new(3, volume_reference).unwrap();
        owner
            .create_dataset_with_root(
                "volume@before",
                volume_snapshot_id,
                DatasetType::Snapshot,
                Vec::new(),
                DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS),
                SyncGuarantee::Local,
                volume_snapshot.snapshot_generation,
                &volume_snapshot.encode(),
            )
            .unwrap();

        let owner = reopen(owner);
        assert_eq!(
            owner.load_snapshot_root(filesystem_snapshot_id).unwrap(),
            filesystem_snapshot
        );
        assert_eq!(
            owner.load_snapshot_root(volume_snapshot_id).unwrap(),
            volume_snapshot
        );
    }

    #[test]
    fn generic_snapshot_root_refuses_snapshot_sources() {
        let source = DatasetRootRef {
            dataset_id: DatasetId::from_bytes([35; 16]),
            kind: DatasetRootKind::Snapshot,
            object_key: ObjectKey::from_bytes32([36; 32]),
            digest: [37; 32],
            semantic_generation: 1,
        };
        assert!(matches!(
            SnapshotRoot::new(2, source),
            Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source root cannot itself be a snapshot"
            ))
        ));
    }

    #[test]
    fn creation_parent_rechecks_original_bytes_even_with_the_same_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "source", 46);
        let snapshot = owner.create_volume_snapshot("source@base").unwrap();
        let id = DatasetId::from_bytes([47; 16]);
        owner.create_dataset_with_root(
            "parent", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
            SyncGuarantee::Local, 1, b"filesystem-root",
        ).unwrap();
        let target = "parent/copy";
        let admitted = owner.check_volume_clone_creation(target, &snapshot.path).unwrap();

        // Simulate an older writer selecting a property edit. Only the
        // catalog bytes change, not the snapshot or parent root reference.
        let mut next = owner.root.clone();
        let catalog = next.catalog.edit();
        catalog.destroy("parent").unwrap();
        catalog.create(
            "parent", id, DatasetType::Filesystem, next.generation,
            b"layout.placement=single\n".to_vec(), DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        next.generation += 1;
        owner.publish_administrative_root(next).unwrap();
        let mut owner = reopen(owner);
        let mut held = owner.open_volume("source").unwrap();
        held.write_blocks(&owner, 0, &[0x5a; 4096]).unwrap();
        let generation = owner.generation();
        let capacity = owner.physical_capacity().unwrap();
        assert!(matches!(
            owner.check_volume_clone_creation(target, &snapshot.path),
            Err(PoolRuntimeError::UnsupportedDatasetProperties(_))
        ));
        assert!(matches!(
            owner.create_admitted_volume_clone(target, &snapshot.path, admitted),
            Err(PoolRuntimeError::UnsupportedDatasetProperties(_))
        ));
        for kind in [DatasetType::Filesystem, DatasetType::Volume] {
            assert!(matches!(
                owner.create_dataset_with_root(
                    target, DatasetId::from_bytes([48; 16]), kind, Vec::new(),
                    DatasetFlags::NONE, SyncGuarantee::Local, 1, b"unpublished",
                ),
                Err(PoolRuntimeError::UnsupportedDatasetProperties(_))
            ));
        }
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.physical_capacity().unwrap(), capacity);
        assert!(!owner.dataset_catalog().contains(target));
        held.flush(&mut owner).unwrap();
        let owner = reopen(owner);
        assert!(!owner.dataset_catalog().contains(target));
        assert_eq!(owner.open_volume("source").unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x5a; 4096]);
    }

    #[test]
    fn admitted_volume_clone_refuses_a_same_name_replacement_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "source", 46);
        let snapshot = owner.create_volume_snapshot("source@base").unwrap();
        let original_parent = DatasetId::from_bytes([47; 16]);
        let replacement_parent = DatasetId::from_bytes([48; 16]);
        let create_parent = |owner: &mut PoolRuntime, id| {
            owner.create_dataset_with_root(
                "parent", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
                SyncGuarantee::Local, 1, b"filesystem-root",
            ).unwrap();
        };
        create_parent(&mut owner, original_parent);
        let destination = "parent/clone";
        let admitted = owner.check_volume_clone_creation(destination, &snapshot.path).unwrap();
        assert_eq!(admitted.parent, Some(original_parent));

        // The recovered catalog still selects the same snapshot, but the
        // name of the destination directory selects a different filesystem.
        owner.rename_dataset("parent", "previous").unwrap();
        create_parent(&mut owner, replacement_parent);
        let mut owner = reopen(owner);
        let fresh = owner.check_volume_clone_creation(destination, &snapshot.path).unwrap();
        assert_eq!(fresh.parent, Some(replacement_parent));
        assert_eq!(fresh.snapshot_reference, admitted.snapshot_reference);
        let generation = owner.generation();
        assert!(matches!(
            owner.create_admitted_volume_clone(destination, &snapshot.path, admitted),
            Err(PoolRuntimeError::InvalidVolume(
                "clone destination parent identity changed after admission"
            ))
        ));

        let mut owner = reopen(owner);
        assert_eq!(owner.generation(), generation);
        assert!(!owner.dataset_catalog().contains(destination));
        let clone = owner.create_admitted_volume_clone(destination, &snapshot.path, fresh).unwrap();
        let owner = reopen(owner);
        assert_eq!(owner.open_volume(destination).unwrap().geometry(), snapshot.geometry);
        assert_eq!(owner.dataset_catalog().lookup(destination), Ok(clone.clone_id));
    }

    #[test]
    fn volume_clone_is_independent_cow_and_retains_snapshot_until_promoted() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "source", 45);
        let mut source = owner.open_volume("source").unwrap();
        source.write_blocks(&owner, 0, &vec![0x11; 4096]).unwrap();
        source.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("source@base").unwrap();

        let created = owner.create_volume_clone("clone", "source@base").unwrap();
        assert_eq!(created.path, "clone");
        assert_eq!(created.source_snapshot_path, "source@base");
        assert_eq!(created.geometry.capacity_bytes, 4 * 1024 * 1024);
        assert!(!created.promoted);

        let mut clone = owner.open_volume("clone").unwrap();
        assert_eq!(clone.read_blocks(&owner, 0, 1).unwrap(), vec![0x11; 4096]);
        clone.write_blocks(&owner, 0, &vec![0x22; 4096]).unwrap();
        clone.flush(&mut owner).unwrap();
        assert_eq!(
            owner
                .open_volume("source")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0x11; 4096]
        );
        assert!(matches!(
            owner.destroy_volume_snapshot("source@base"),
            Err(PoolRuntimeError::Catalog(CatalogError::LineageInUse))
        ));
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);

        let mut owner = reopen(owner);
        assert_eq!(
            owner
                .open_volume("clone")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0x22; 4096]
        );
        assert_eq!(
            owner
                .open_volume("source")
                .unwrap()
                .read_blocks(&owner, 0, 1)
                .unwrap(),
            vec![0x11; 4096]
        );

        let promoted = owner.promote_volume_clone("clone").unwrap();
        assert!(promoted.promoted);
        owner.destroy_volume_snapshot("source@base").unwrap();
        assert!(owner.open_volume("clone").is_ok());
        assert!(matches!(
            owner.destroy_volume_clone("clone"),
            Err(PoolRuntimeError::InvalidVolume(
                "dataset is not an unpromoted volume clone"
            ))
        ));
    }

    #[test]
    fn admitted_volume_clone_destroy_refuses_a_changed_clone_root() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "source", 46);
        owner.create_volume_snapshot("source@base").unwrap();
        let created = owner.create_volume_clone("clone", "source@base").unwrap();
        let admitted = owner.check_volume_clone_destroy("clone").unwrap();

        let mut clone = owner.open_volume("clone").unwrap();
        let contents = vec![0x42; 4096];
        clone.write_blocks(&owner, 0, &contents).unwrap();
        clone.flush(&mut owner).unwrap();
        let mut owner = reopen(owner);
        let generation = owner.generation();
        assert_eq!(owner.dataset_catalog().lookup("clone"), Ok(created.clone_id));
        assert!(matches!(
            owner.destroy_admitted_volume_clone("clone", admitted),
            Err(PoolRuntimeError::InvalidVolume(
                "clone identity or lineage changed during writable recovery"
            ))
        ));
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.pending_volume_reclaim_objects(), 0);
        let clone = owner.open_volume("clone").unwrap();
        assert_eq!(clone.read_blocks(&owner, 0, 1).unwrap(), contents);
        let fresh = owner.check_volume_clone_destroy("clone").unwrap();
        owner.destroy_admitted_volume_clone("clone", fresh).unwrap();
        assert!(owner.open_volume("clone").is_err());
        assert!(owner.dataset_catalog().contains("source@base"));
    }

    #[test]
    fn volume_clone_destroy_releases_snapshot_lineage() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "source", 46);
        owner.create_volume_snapshot("source@base").unwrap();
        let clone = owner.create_volume_clone("clone", "source@base").unwrap();

        assert_eq!(owner.destroy_volume_clone("clone").unwrap().clone, clone);
        owner.destroy_volume_snapshot("source@base").unwrap();
        let owner = reopen(owner);
        assert!(owner.open_volume("clone").is_err());
        assert!(owner.dataset_catalog().lookup("source@base").is_err());
    }

    #[test]
    fn generic_snapshot_reopen_refuses_corruption_and_source_mismatch() {
        let corrupt_dir = tempfile::tempdir().unwrap();
        let mut corrupt = runtime(corrupt_dir.path());
        let corrupt_volume_id = create_volume(&mut corrupt, "volume", 38);
        corrupt.create_volume_snapshot("volume@before").unwrap();
        let corrupt_snapshot_id = corrupt.dataset_catalog().lookup("volume@before").unwrap();
        let corrupt_reference = corrupt.dataset_root(corrupt_snapshot_id).unwrap();
        corrupt
            .pool_mut()
            .put(
                DeviceIoClass::Data,
                corrupt_reference.object_key,
                b"corrupt snapshot root",
            )
            .unwrap();
        corrupt.pool_mut().sync_all().unwrap();
        let corrupt_config = corrupt.pool().config().clone();
        drop(corrupt);
        let corrupt_pool = Pool::open(
            corrupt_config,
            PoolProperties::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        assert!(PoolRuntime::open(corrupt_pool).is_err());

        let mismatch_dir = tempfile::tempdir().unwrap();
        let mut mismatch = runtime(mismatch_dir.path());
        let source_id = DatasetId::from_bytes([39; 16]);
        mismatch
            .create_dataset_with_root(
                "filesystem",
                source_id,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"filesystem-root",
            )
            .unwrap();
        let source_reference = mismatch.dataset_root(source_id).unwrap();
        let snapshot_id = DatasetId::from_bytes([40; 16]);
        let snapshot = SnapshotRoot::new(2, source_reference).unwrap();
        mismatch
            .create_dataset_with_root(
                "filesystem@before",
                snapshot_id,
                DatasetType::Snapshot,
                Vec::new(),
                DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS),
                SyncGuarantee::Local,
                snapshot.snapshot_generation,
                &snapshot.encode(),
            )
            .unwrap();
        let mismatched_source = DatasetRootRef {
            dataset_id: corrupt_volume_id,
            ..source_reference
        };
        let mismatched_snapshot = SnapshotRoot::new(3, mismatched_source).unwrap();
        mismatch
            .publish_dataset_root(
                snapshot_id,
                DatasetRootKind::Snapshot,
                mismatched_snapshot.snapshot_generation,
                &mismatched_snapshot.encode(),
            )
            .unwrap();
        let mismatch_config = mismatch.pool().config().clone();
        drop(mismatch);
        let mismatch_pool = Pool::open(
            mismatch_config,
            PoolProperties::default(),
            &StoreOptions::default(),
        )
        .unwrap();
        assert!(matches!(
            PoolRuntime::open(mismatch_pool),
            Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source identity does not match its target path"
            ))
        ));
    }

    #[test]
    fn volume_snapshot_catalog_flags_require_valid_volume_root_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner
            .create_dataset_with_root(
                "vol@bad",
                DatasetId::from_bytes([18; 16]),
                DatasetType::Snapshot,
                Vec::new(),
                DatasetFlags::READONLY.union(DatasetFlags::CHECKSUMS),
                SyncGuarantee::Local,
                1,
                b"not-a-volume-snapshot-root",
            )
            .unwrap();

        assert!(matches!(
            owner.list_volume_snapshots(),
            Err(PoolRuntimeError::InvalidSnapshot(
                "bad snapshot-root header"
            ))
        ));
    }

    #[test]
    fn volume_snapshot_wrong_source_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "first", 19);
        create_volume(&mut owner, "second", 20);
        owner.create_volume_snapshot("first@before").unwrap();

        let first_id = owner.root.catalog.lookup("first").unwrap();
        let snapshot_id = owner.root.catalog.lookup("first@before").unwrap();
        let snapshot_reference = owner.root.dataset_roots.get(&snapshot_id).unwrap();
        let snapshot_root =
            decode_snapshot_root(&load_immutable_object(&owner.pool, snapshot_reference).unwrap())
                .unwrap();
        owner.root.catalog.edit().rename("first", "renamed").unwrap();
        owner.root.catalog.edit()
            .rename("renamed@before", "second@before")
            .unwrap();
        assert_eq!(owner.root.catalog.lookup("renamed").unwrap(), first_id);

        assert!(matches!(
            owner.validate_volume_snapshot("second@before", snapshot_reference, &snapshot_root,),
            Err(PoolRuntimeError::InvalidSnapshot(
                "snapshot source identity does not match its target path"
            ))
        ));
    }

    #[test]
    fn volume_snapshot_follows_atomic_source_rename_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let volume_id = create_volume(&mut owner, "vol", 21);
        let snapshot = owner.create_volume_snapshot("vol@before").unwrap();

        assert_eq!(owner.rename_dataset("vol", "renamed").unwrap(), volume_id);

        let owner = reopen(owner);
        assert_eq!(
            owner.open_volume("renamed").unwrap().dataset_id(),
            volume_id
        );
        assert!(owner.open_volume("vol").is_err());
        assert_eq!(
            owner.list_volume_snapshots().unwrap(),
            vec![VolumeSnapshotSummary {
                path: "renamed@before".to_string(),
                source_path: "renamed".to_string(),
                ..snapshot
            }]
        );
    }

    #[test]
    fn released_volume_stays_readable_through_the_original_open_handle() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "held", 43);
        let mut handle = owner.open_volume("held").unwrap();
        let payload = vec![0x71; 8192];
        handle.write_blocks(&owner, 0, &payload).unwrap();
        handle.flush(&mut owner).unwrap();

        let removed = owner.destroy_volume("held").unwrap();
        assert!(!owner.dataset_catalog().contains("held"));
        assert_eq!(handle.read_blocks(&owner, 0, 2).unwrap(), payload);
        assert!(removed.reclaim.pending_objects > 0);
        assert!(removed.reclaim.handoff_error.is_none());

        create_volume(&mut owner, "unrelated", 44);
        let unrelated = owner.destroy_volume("unrelated").unwrap();
        assert_eq!(unrelated.reclaim.pending_plans, 1);
        assert!(unrelated.reclaim.handed_off_objects > 0);
        assert_eq!(handle.read_blocks(&owner, 0, 2).unwrap(), payload);

        drop(handle);
        let resumed = owner.resume_volume_reclaim(VOLUME_RECLAIM_HANDOFF_LIMIT, volume_retirement::ReleaseScope::Online);
        assert!(resumed.handed_off_objects > 0);
        assert_eq!(resumed.pending_objects, 0);
        assert_eq!(resumed.pending_plans, 0);
        assert!(resumed.handoff_error.is_none());
    }

    #[test]
    fn prepared_volume_read_joins_allocations_across_one_hole_block() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let first = [[1; BLOCK], [2; BLOCK]].concat();
        let second = [[3; BLOCK], [4; BLOCK]].concat();
        volume.write_blocks(&pool, 0, &first).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, 2, &second).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, 4, &[5; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();

        let read = volume.prepare_local_export_read(&pool, 1, 2).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[2; BLOCK], [3; BLOCK]].concat());
        assert!(volume.prepare_local_export_read(&pool, 1, 4).unwrap().is_none());
        assert!(volume.prepare_local_export_read(&pool, 3, 3).unwrap().is_none());

        volume.write_blocks(&pool, 6, &[6; BLOCK]).unwrap();
        volume.write_blocks(&pool, 9, &[9; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let read = volume.prepare_local_export_read(&pool, 4, 3).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[5; BLOCK], [0; BLOCK], [6; BLOCK]].concat());
        assert!(volume.prepare_local_export_read(&pool, 6, 4).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_walks_only_one_clean_leaf_to_the_depth_limit() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let capacity = (1_u64 << 60) + BLOCK as u64;
        pool.create_volume("vol", DatasetId::from_bytes([5; 16]), capacity, Vec::new(),
                           DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, 3, &[2; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        assert_eq!(volume.root.geometry.map_level(), PreparedMemberNodeWalk::MAX_PATH_LEVEL);
        let start = u64::from(BLOCKS) - 1;
        let missing = volume.prepare_volume_map_read(&pool, start, 2, false)
            .unwrap().unwrap().read().unwrap();
        assert!(missing.finish(&pool, false).unwrap().is_none());
        // The standalone route can return the verified hole without another read.
        let missing = volume.prepare_volume_map_read(&pool, start, 2, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Complete(bytes)) = missing.finish(&pool, true).unwrap() else {
            panic!("expected a verified cross-leaf hole");
        };
        assert_eq!(bytes, vec![0; 2 * BLOCK]);
        let map = volume.prepare_volume_map_read(&pool, 3, 1, false).unwrap().unwrap().read().unwrap();
        assert_eq!(map.singleton_path().interior.iter().flatten().count(), usize::from(PreparedMemberNodeWalk::MAX_PATH_LEVEL));
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, false).unwrap() else {
            panic!("expected a pinned data read");
        };
        assert_eq!(read.read().unwrap().unwrap(), vec![2; BLOCK]);
        let absence = volume.prepare_volume_map_read(&pool, u64::from(BLOCKS), 1, false)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Complete(bytes)) = absence.finish(&pool, false).unwrap() else {
            panic!("expected verified absence");
        };
        assert_eq!(bytes, vec![0; BLOCK]);
        let absence = volume.prepare_volume_map_read(&pool, u64::from(BLOCKS), 1, false)
            .unwrap().unwrap().read().unwrap();
        let level = volume.root.geometry.map_level();
        let root = load_immutable_ref(pool.pool(), volume.root.map_root.unwrap()).unwrap();
        let interior = select_volume_map_child(&root, level, 0).unwrap().unwrap();
        let bytes = load_immutable_ref(pool.pool(), interior).unwrap();
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, interior.object_key, &bytes).unwrap();
        assert!(absence.finish(&pool, false).unwrap().is_none());
        volume.write_blocks(&pool, 3, &[3; BLOCK]).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, 3, 1, false).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_checks_both_paths_at_the_top_split() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let boundary = 1_u64 << 60;
        pool.create_volume("vol", DatasetId::from_bytes([5; 16]), boundary + 2 * BLOCK as u64,
                           Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        let start = boundary / BLOCK as u64 - 1;
        let bytes = [[3; BLOCK], [4; BLOCK]].concat();
        volume.write_blocks(&pool, start, &bytes).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, start, 2, false)
            .unwrap().unwrap().read().unwrap();
        assert_eq!(map.singleton_path().interior.iter().flatten().count(), PreparedMemberNodeWalk::MAX_TWO_PATH_INTERIOR);
        assert!(map.singleton_path().leaves.iter().all(Option::is_some));
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, false).unwrap() else {
            panic!("expected data from both verified leaves");
        };
        assert!(!read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), bytes);
        assert!(volume.prepare_volume_map_read(&pool, start - 16, 17, false).unwrap().is_none());

        let level = volume.root.geometry.map_level();
        let mut right = volume.root.map_root.unwrap();
        for depth in (1..=level).rev() {
            let node = load_immutable_ref(pool.pool(), right).unwrap();
            right = select_volume_map_child(&node, depth, u8::from(depth == level)).unwrap().unwrap();
        }
        let map = volume.prepare_volume_map_read(&pool, start, 2, false)
            .unwrap().unwrap().read().unwrap();
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, right.object_key, b"other bytes").unwrap();
        assert!(map.finish(&pool, false).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_mirror_split_rejects_stale_second_path() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
        for image in &images {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                .set_len(32 << 20).unwrap();
        }
        let mut pool = PoolRuntime::open_block_devices(
            dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        ).unwrap();
        let boundary = 1_u64 << 60;
        let start = boundary / BLOCK as u64 - 1;
        pool.create_volume("vol", DatasetId::from_bytes([5; 16]), boundary + 3 * BLOCK as u64,
                           Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, start, &[3; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let expected = [[3; BLOCK], [0; BLOCK]].concat();
        for standalone in [true, false] {
            let map = volume.prepare_volume_map_read(&pool, start, 2, standalone)
                .unwrap().unwrap().read().unwrap();
            let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, standalone).unwrap() else {
                panic!("expected a detached allocation beside a verified absent path");
            };
            assert_eq!(read.read().unwrap().unwrap(), expected);
        }
        volume.write_blocks(&pool, start + 2, &[5; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        for standalone in [true, false] {
            let map = volume.prepare_volume_map_read(&pool, start, 2, standalone)
                .unwrap().unwrap().read().unwrap();
            // A present leaf containing only a non-overlapping allocation
            // is still a hole in the requested slice.
            let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, standalone).unwrap() else {
                panic!("expected a detached allocation beside a verified mapped hole");
            };
            assert_eq!(read.read().unwrap().unwrap(), expected);
        }

        for (start, count, expected) in [
            (start, 3, [[3; BLOCK], [0; BLOCK], [5; BLOCK]].concat()),
            (start - 1, 5, [[0; BLOCK], [3; BLOCK], [0; BLOCK], [5; BLOCK], [0; BLOCK]].concat()),
        ] {
            for standalone in [true, false] {
                let map = volume.prepare_volume_map_read(&pool, start, count, standalone)
                    .unwrap().unwrap().read().unwrap();
                let LocalExportBlockRead::Detached(read) = map.finish(&pool, standalone).unwrap().unwrap() else {
                    panic!("expected a detached cross-leaf allocation pair");
                };
                assert_eq!(read.read().unwrap().unwrap(), expected);
            }
        }

        volume.write_blocks(&pool, start + 1, &[4; BLOCK]).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, start, 2, true).unwrap().is_none());
        volume.flush(&mut pool).unwrap();
        let expected = [[3; BLOCK], [4; BLOCK]].concat();
        for standalone in [true, false] {
            let map = volume.prepare_volume_map_read(&pool, start, 2, standalone)
                .unwrap().unwrap().read().unwrap();
            let LocalExportBlockRead::Detached(read) = map.finish(&pool, standalone).unwrap().unwrap() else {
                panic!("expected a detached cross-leaf allocation pair");
            };
            assert_eq!(read.read().unwrap().unwrap(), expected);
        }

        let level = volume.root.geometry.map_level();
        let root = load_immutable_ref(pool.pool(), volume.root.map_root.unwrap()).unwrap();
        let right = select_volume_map_child(&root, level, 1).unwrap().unwrap();
        let map = volume.prepare_volume_map_read(&pool, start, 2, true)
            .unwrap().unwrap().read().unwrap();
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, right.object_key, b"other bytes").unwrap();
        assert!(map.finish(&pool, true).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_pads_only_the_checked_absent_neighbor() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let blocks = u64::from(BLOCKS);
        volume.write_blocks(&pool, blocks - 1, &[2; BLOCK]).unwrap();
        volume.write_blocks(&pool, 2 * blocks, &[3; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        for (start, expected) in [(blocks - 1, [[2; BLOCK], [0; BLOCK]]),
                                  (2 * blocks - 1, [[0; BLOCK], [3; BLOCK]])] {
            let map = volume.prepare_volume_map_read(&pool, start, 2, true)
                .unwrap().unwrap().read().unwrap();
            let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
                panic!("expected a pinned data read and checked hole");
            };
            assert!(read.defers_range_receipt());
            assert_eq!(read.read().unwrap().unwrap(), expected.concat());
        }
        volume.write_blocks(&pool, blocks, &[4; BLOCK]).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, blocks - 1, 2, true).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_pads_both_sides_of_one_mapped_span() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, 3, &[7; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, 2, 3, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned data read and checked padding");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), [[0; BLOCK], [7; BLOCK], [0; BLOCK]].concat());
        let map = volume.prepare_volume_map_read(&pool, 2, 3, false)
            .unwrap().unwrap().read().unwrap();
        assert!(matches!(map.finish(&pool, false).unwrap(), Some(LocalExportBlockRead::Complete(_))));
    }

    #[test]
    fn prepared_volume_read_short_sparse_pair_stays_standalone() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, 0, &[7; 2 * BLOCK]).unwrap();
        volume.write_blocks(&pool, 5, &[8; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let expected = volume.read_blocks(&pool, 1, 6).unwrap();
        for standalone in [true, false] {
            let map = volume.prepare_volume_map_read(&pool, 1, 6, standalone)
                .unwrap().unwrap().read().unwrap();
            match (standalone, map.finish(&pool, standalone).unwrap().unwrap()) {
                (true, LocalExportBlockRead::Detached(read)) => {
                    assert!(matches!(&read.read.output, VolumeReadOutput::Scatter { slices, .. } if slices.len() == 2));
                    assert_eq!(read.read().unwrap().unwrap(), expected);
                }
                (false, LocalExportBlockRead::Complete(bytes)) => assert_eq!(bytes, expected),
                _ => panic!("short shared pair must detach only for standalone"),
            }
        }
        volume.write_blocks(&pool, 5, &[9; 2 * BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let expected = volume.read_blocks(&pool, 1, 7).unwrap();
        for standalone in [true, false] {
            let map = volume.prepare_volume_map_read(&pool, 1, 7, standalone)
                .unwrap().unwrap().read().unwrap();
            match (standalone, map.finish(&pool, standalone).unwrap().unwrap()) {
                (true, LocalExportBlockRead::Detached(read)) => {
                    assert!(read.defers_range_receipt());
                    assert_eq!(read.read().unwrap().unwrap(), expected);
                }
                (false, LocalExportBlockRead::Complete(bytes)) => assert_eq!(bytes, expected),
                _ => panic!("distinct sparse pair must detach only for standalone"),
            }
        }
        // A short contiguous read of the second allocation keeps the old plan.
        let map = volume.prepare_volume_map_read(&pool, 5, 2, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected the contiguous read plan");
        };
        assert!(!read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), vec![9; 2 * BLOCK]);
    }

    #[test]
    fn prepared_volume_read_shared_allocation_bounds_sparse_span_count() {
        use volume_ranges::{BLOCK, BLOCKS, PAYLOAD_BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        for n in 0..PAYLOAD_BLOCKS {
            volume.write_blocks(&pool, (n * 2) as u64, &vec![n as u8 + 1; BLOCK]).unwrap();
        }
        volume.flush(&mut pool).unwrap();
        let count = u64::from(BLOCKS);
        let map = volume.prepare_volume_map_read(&pool, 0, count, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected one pinned allocation for all sparse spans");
        };
        assert!(matches!(&read.read.output, VolumeReadOutput::Scatter { slices, .. } if slices.len() == PAYLOAD_BLOCKS));
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, 0, count).unwrap());
        for (block, byte) in [(2, 21), (4, 22)] {
            volume.write_blocks(&pool, block, &[byte; BLOCK]).unwrap();
            volume.flush(&mut pool).unwrap();
            let map = volume.prepare_volume_map_read(&pool, 0, count, true)
                .unwrap().unwrap().read().unwrap();
            let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
                panic!("expected a pinned scatter for the interleaved allocations");
            };
            assert!(matches!(&read.read.output, VolumeReadOutput::Scatter { slices, .. }
                if slices.len() == PAYLOAD_BLOCKS && slices[1].allocation == 1
                    && slices[2].allocation == if block == 2 { 0 } else { 2 }));
            assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, 0, count).unwrap());
        }
    }

    #[test]
    fn prepared_volume_read_full_padding_detaches_three_allocations() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let count = u64::from(BLOCKS);
        volume.write_blocks(&pool, count + 1, &[7; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, count, count, false).unwrap().is_none());
        assert!(volume.prepare_volume_map_read(&pool, count, count + 1, true).unwrap().is_none());
        let map = volume.prepare_volume_map_read(&pool, count, count, true).unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected one pinned allocation with padding");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, count, count).unwrap());
        volume.write_blocks(&pool, count + 4, &[8; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, count, count, true).unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned pair with padding");
        };
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, count, count).unwrap());
        volume.write_blocks(&pool, 2 * count - 2, &[9; 2 * BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, count, count, true).unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned fragmented range");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, count, count).unwrap());
    }

    #[test]
    fn prepared_volume_read_large_hole_in_a_present_leaf_needs_exact_coverage() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let blocks = u64::from(BLOCKS) / 2;
        let start = 2;
        volume.write_blocks(&pool, start - 1, &[7; BLOCK]).unwrap();
        volume.write_blocks(&pool, start + blocks, &[8; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, start, blocks, false).unwrap().is_none());
        let map = volume.prepare_volume_map_read(&pool, start, blocks, true)
            .unwrap().unwrap().read().unwrap();
        assert!(map.singleton_path().leaves[0].is_some());
        let Some(LocalExportBlockRead::Complete(bytes)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a verified hole within the mapped leaf");
        };
        assert_eq!(bytes, vec![0; blocks as usize * BLOCK]);
        volume.write_blocks(&pool, start + blocks - 1, &[9; BLOCK]).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, start, blocks, true).unwrap().is_none());
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, start, blocks, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected the allocation reaching into the hole");
        };
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, blocks).unwrap());
    }

    #[test]
    fn prepared_volume_read_terminal_hole_requires_current_births() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, 0, &[7; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let resolve = |block| volume.prepare_volume_map_read(&pool, block, 1, true)
            .unwrap().unwrap().read().unwrap();
        let data = resolve(0);
        let hole = resolve(1);
        let admission = pool.standalone_checkpoint_admission();
        let _turn = admission.reserve().unwrap();
        let reads = pool.pool().stats().total_read_ops;
        assert_eq!(data.current_hole_len(&pool), None);
        assert_eq!(hole.current_hole_len(&pool), Some(BLOCK));
        assert_eq!(pool.pool().stats().total_read_ops, reads);
        assert!(!pool.standalone_checkpoint_pins_active());

        let key = volume.root.map_root.unwrap().object_key;
        let (bytes, _) = pool.pool().get_with_current_receipt(DeviceIoClass::Data, key).unwrap().unwrap();
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, key, &bytes).unwrap();
        assert_eq!(hole.current_hole_len(&pool), None);
    }

    #[test]
    fn prepared_volume_read_full_verified_hole_checks_both_leaves() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let count = u64::from(BLOCKS);
        let start = count / 2;
        let assert_hole = |volume: &PoolVolume, pool: &PoolRuntime, start| {
            let map = volume.prepare_volume_map_read(pool, start, count, true)
                .unwrap().unwrap().read().unwrap();
            let reads = pool.pool().stats().total_read_ops;
            assert_eq!(map.current_hole_len(pool), Some(VOLUME_CHUNK_SIZE));
            assert_eq!(pool.pool().stats().total_read_ops, reads);
            let Some(LocalExportBlockRead::Complete(bytes)) = map.finish(pool, true).unwrap() else {
                panic!("expected a verified hole");
            };
            assert_eq!(bytes, vec![0; VOLUME_CHUNK_SIZE]);
        };
        volume.write_blocks(&pool, 0, &[7; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        assert_hole(&volume, &pool, count);
        assert_hole(&volume, &pool, start);
        volume.write_blocks(&pool, start + count, &[8; BLOCK]).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, start, count, true).unwrap().is_none());
        volume.flush(&mut pool).unwrap();
        assert_hole(&volume, &pool, start);
        volume.write_blocks(&pool, start + count - 1, &[9; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, start, count, true)
            .unwrap().unwrap().read().unwrap();
        assert_eq!(map.current_hole_len(&pool), None);
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("populated block must not be returned as a hole");
        };
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, count).unwrap());

        let map = volume.prepare_volume_map_read(&pool, count - 1, 2, true)
            .unwrap().unwrap().read().unwrap();
        assert_eq!(map.current_hole_len(&pool), Some(2 * BLOCK));
        let root = volume.root.map_root.unwrap();
        let right = lookup_volume_map(pool.pool(), Some(root), volume.root.geometry.map_level(), 1)
            .unwrap().unwrap().object_key;
        let (bytes, _) = pool.pool().get_with_current_receipt(DeviceIoClass::Data, right).unwrap().unwrap();
        pool.pool_mut().put_with_receipt(DeviceIoClass::Data, right, &bytes).unwrap();
        let path = map.singleton_path();
        assert!(path.leaves[0].as_ref().unwrap().0.is_current(pool.pool()));
        assert!(!path.leaves[1].as_ref().unwrap().0.is_current(pool.pool()));
        assert_eq!(map.current_hole_len(&pool), None);
    }

    #[test]
    fn prepared_volume_read_full_padding_accepts_a_verified_empty_neighbor() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let count = u64::from(BLOCKS);
        volume.write_blocks(&pool, count - 2, &[7; BLOCK]).unwrap();
        volume.write_blocks(&pool, 2 * count + 1, &[8; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        for present in [false, true] {
            if present {
                // Map a block between the two requests, outside both ranges.
                volume.write_blocks(&pool, count + count / 2, &[9; BLOCK]).unwrap();
                volume.flush(&mut pool).unwrap();
            }
            for (start, blocks) in [(count / 2, count - 2), (count + count / 2 + 1, count - 2)] {
                let map = volume.prepare_volume_map_read(&pool, start, blocks, true)
                    .unwrap().unwrap().read().unwrap();
                let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
                    panic!("expected one pinned allocation beside a verified empty range");
                };
                assert!(read.defers_range_receipt());
                assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, blocks).unwrap());
            }
        }
        volume.write_blocks(&pool, count + 1, &[10; BLOCK]).unwrap();
        volume.write_blocks(&pool, count + 3, &[11; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, count / 2, count - 2, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned pair after filling the hole");
        };
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, count / 2, count - 2).unwrap());

        volume.write_blocks(&pool, count + 5, &[12; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, count / 2, count - 2, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned fragmented range");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, count / 2, count - 2).unwrap());
    }

    #[test]
    fn prepared_volume_read_full_cross_leaf_pair_beside_a_hole() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        let count = u64::from(BLOCKS);
        let start = count / 2;
        for (id, name, first, last, outside, third) in [
            (5, "left", start + 1, count - 2, start + count, count + 1),
            (6, "right", count + 1, start + count - 2, start - 1, count - 2),
        ] {
            create_volume(&mut pool, name, id);
            let mut volume = pool.open_volume_export(name).unwrap();
            volume.write_blocks(&pool, first, &[7; BLOCK]).unwrap();
            volume.write_blocks(&pool, last, &[8; BLOCK]).unwrap();
            volume.flush(&mut pool).unwrap();
            let map = volume.prepare_volume_map_read(&pool, start, count, true)
                .unwrap().unwrap().read().unwrap();
            let Some(LocalExportBlockRead::Detached(shared)) = map.finish(&pool, true).unwrap() else {
                panic!("expected one pinned allocation for both spans");
            };
            assert!(matches!(&shared.read.output, VolumeReadOutput::Scatter { slices, .. } if slices.len() == 2));
            assert_eq!(shared.read().unwrap().unwrap(), volume.read_blocks(&pool, start, count).unwrap());
            volume.write_blocks(&pool, last, &[11; BLOCK]).unwrap();
            volume.flush(&mut pool).unwrap();
            for mapped_neighbor in [false, true] {
                if mapped_neighbor {
                    volume.write_blocks(&pool, outside, &[9; BLOCK]).unwrap();
                    volume.flush(&mut pool).unwrap();
                }
                let map = volume.prepare_volume_map_read(&pool, start, count, true)
                    .unwrap().unwrap().read().unwrap();
                let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
                    panic!("expected a pinned pair and a verified hole");
                };
                assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, count).unwrap());
            }
            volume.write_blocks(&pool, third, &[10; BLOCK]).unwrap();
            volume.flush(&mut pool).unwrap();
            let map = volume.prepare_volume_map_read(&pool, start, count, true)
                .unwrap().unwrap().read().unwrap();
            let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
                panic!("expected a pinned fragmented range");
            };
            assert!(read.defers_range_receipt());
            assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, count).unwrap());
        }
    }

    #[test]
    fn prepared_volume_read_short_cross_leaf_scatter_follows_contiguous_plan() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        let start = boundary - 6;
        volume.write_blocks(&pool, start, &[7; BLOCK]).unwrap();
        volume.write_blocks(&pool, boundary - 1, &[8; BLOCK]).unwrap();
        volume.write_blocks(&pool, boundary, &[9; 5 * BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, boundary - 1, 2, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected the contiguous plan to keep priority");
        };
        assert!(matches!(read.read.output, VolumeReadOutput::Range { .. }));
        assert_eq!(read.read().unwrap().unwrap(), [[8; BLOCK], [9; BLOCK]].concat());

        for standalone in [false, true] {
            let map = volume.prepare_volume_map_read(&pool, start, 12, true)
                .unwrap().unwrap().read().unwrap();
            match (standalone, map.finish(&pool, standalone).unwrap()) {
                (false, None) => {},
                (true, Some(LocalExportBlockRead::Detached(read))) => {
                    assert!(matches!(read.read.output, VolumeReadOutput::Scatter { .. }));
                    assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, 12).unwrap());
                }
                _ => panic!("only standalone may use the short scatter plan"),
            }
        }
    }

    #[test]
    fn prepared_volume_read_full_cross_leaf_scatter_retains_span_limit() {
        use volume_ranges::{BLOCK, BLOCKS, PAYLOAD_BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let count = u64::from(BLOCKS);
        let start = count / 2;
        for n in 0..PAYLOAD_BLOCKS - 1 {
            volume.write_blocks(&pool, start + 2 * n as u64, &[3; BLOCK]).unwrap();
        }
        volume.write_blocks(&pool, count + 1, &[4; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, start, count, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned scatter read across two leaves");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, count).unwrap());

        // The extra sparse span also introduces a third allocation.
        volume.write_blocks(&pool, count + 3, &[5; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, start, count, true)
            .unwrap().unwrap().read().unwrap();
        assert!(map.finish(&pool, true).unwrap().is_none());
        // Drop one leading span: now the three objects fit the span budget.
        let map = volume.prepare_volume_map_read(&pool, start + 1, count - 1, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned fragmented range");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start + 1, count - 1).unwrap());
    }

    #[test]
    fn prepared_volume_read_full_cross_leaf_detaches_clipped_spans() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let count = u64::from(BLOCKS);
        let start = count / 2;
        // Clip the first and last allocations without changing what is verified.
        volume.write_blocks(&pool, start - 1, &[7; 2 * BLOCK]).unwrap();
        volume.write_blocks(&pool, start + count - 1, &[8; 2 * BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        assert!(volume.prepare_volume_map_read(&pool, start, count, false).unwrap().is_none());
        let map = volume.prepare_volume_map_read(&pool, start, count, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned cross-leaf pair");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, count).unwrap());
        volume.write_blocks(&pool, count + 1, &[9; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let map = volume.prepare_volume_map_read(&pool, start, count, true)
            .unwrap().unwrap().read().unwrap();
        let Some(LocalExportBlockRead::Detached(read)) = map.finish(&pool, true).unwrap() else {
            panic!("expected a pinned fragmented range");
        };
        assert!(read.defers_range_receipt());
        assert_eq!(read.read().unwrap().unwrap(), volume.read_blocks(&pool, start, count).unwrap());
    }

    #[test]
    fn prepared_volume_read_uses_mapless_export_and_staged_edits() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let plain = pool.open_volume("vol").unwrap();
        assert!(plain.read_private_export_blocks(1, 1, false).unwrap().is_none());
        drop(plain);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let blocks = u64::from(BLOCKS);
        assert_eq!(volume.read_private_export_blocks(3, blocks, false).unwrap().unwrap(), vec![0; VOLUME_CHUNK_SIZE]);
        assert!(volume.read_private_export_blocks(3, blocks + 1, false).unwrap().is_none());
        assert!(volume.read_private_export_blocks(u64::MAX, 1, false).is_err());
        let boundary = (VOLUME_CHUNK_SIZE / BLOCK) as u64;
        volume.write_blocks(&pool, boundary - 1, &[2; BLOCK]).unwrap();
        volume.write_blocks(&pool, boundary + 2, &[3; BLOCK]).unwrap();
        assert_eq!(volume.read_private_export_blocks(boundary - 1, 4, false).unwrap().unwrap(),
                   [[2; BLOCK], [0; BLOCK], [0; BLOCK], [3; BLOCK]].concat());
        assert_eq!(volume.read_private_export_blocks(boundary - 1, blocks, false).unwrap().unwrap(),
                   volume.read_blocks(&pool, boundary - 1, blocks).unwrap());
        volume.flush(&mut pool).unwrap();
        assert!(volume.read_private_export_blocks(boundary - 1, 4, false).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_entirely_from_admitted_edits() {
        use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        volume.write_blocks(&pool, 3, &[1; BLOCK * 3]).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, 3, &[2; BLOCK]).unwrap();
        volume.zero_blocks(&pool, 4, 1).unwrap();
        assert_eq!(volume.read_private_export_blocks(3, 2, false).unwrap().unwrap(),
                   volume.read_blocks(&pool, 3, 2).unwrap());
        assert_eq!(volume.read_private_export_blocks(4, 1, false).unwrap().unwrap(), vec![0; BLOCK]);
        assert!(volume.read_private_export_blocks(3, 3, false).unwrap().is_none());
        assert!(volume.read_private_export_blocks(3, (PAYLOAD_BLOCKS + 1) as u64, false).unwrap().is_none());
        assert!(volume.read_private_export_blocks(u64::MAX, 1, false).is_err());
        volume.flush(&mut pool).unwrap();
        assert!(volume.read_private_export_blocks(3, 2, false).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_entirely_from_admitted_edits_across_leaves() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        volume.write_blocks(&pool, boundary - 2, &[1; BLOCK * 4]).unwrap();
        volume.flush(&mut pool).unwrap();

        volume.zero_blocks(&pool, boundary, 1).unwrap();
        assert!(volume.read_private_export_blocks(boundary - 1, 2, false).unwrap().is_none());
        volume.write_blocks(&pool, boundary - 1, &[2; BLOCK]).unwrap();
        assert_eq!(volume.read_private_export_blocks(boundary - 1, 2, false).unwrap().unwrap(),
                   [[2; BLOCK], [0; BLOCK]].concat());
        assert!(volume.read_private_export_blocks(boundary - 2, 3, false).unwrap().is_none());
        assert!(volume.read_private_export_blocks(boundary - 1, 3, false).unwrap().is_none());

        let blocks = 32;
        let first = boundary - 16;
        volume.write_blocks(&pool, first, &vec![7; BLOCK * 16]).unwrap();
        volume.write_blocks(&pool, boundary, &vec![8; BLOCK * 17]).unwrap();
        volume.zero_blocks(&pool, boundary, 1).unwrap();
        assert_eq!(volume.read_private_export_blocks(first, blocks, false).unwrap().unwrap(),
                   volume.read_blocks(&pool, first, blocks).unwrap());
        assert!(volume.read_private_export_blocks(first, blocks + 1, false).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_full_standalone_overlay_checks_all_mapped_blocks() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let count = u64::from(BLOCKS);
        let start = count - 2;
        let end = start + count;
        volume.write_blocks(&pool, start, &[1; 2 * BLOCK]).unwrap();
        volume.write_blocks(&pool, end - 2, &[2; 2 * BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();

        volume.write_blocks(&pool, start, &[3; BLOCK]).unwrap();
        volume.zero_blocks(&pool, start + 1, 1).unwrap();
        volume.write_blocks(&pool, end - 2, &[4; BLOCK]).unwrap();
        assert!(volume.read_private_export_blocks(start, count, true).unwrap().is_none());
        volume.write_blocks(&pool, end - 1, &[5; BLOCK]).unwrap();
        assert_eq!(volume.read_private_export_blocks(start, count, true).unwrap().unwrap(),
                   volume.read_blocks(&pool, start, count).unwrap());
        assert!(volume.read_private_export_blocks(start, count + 1, true).unwrap().is_none());
        assert!(volume.read_private_export_blocks(start, count, false).unwrap().is_none());
    }

    #[test]
    fn prepared_volume_read_overlays_known_holes_in_dirty_leaves() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        volume.write_blocks(&pool, boundary - 3, &[[1; BLOCK], [2; BLOCK]].concat()).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.zero_blocks(&pool, boundary - 2, 1).unwrap();
        volume.write_blocks(&pool, boundary - 1, &[3; BLOCK]).unwrap();
        assert!(volume.read_private_export_blocks(boundary - 2, 4, true).unwrap().is_none());
        volume.write_blocks(&pool, boundary + 2, &[4; BLOCK]).unwrap();
        let first = boundary - 2;
        let bytes = volume.read_private_export_blocks(first, 5, true).unwrap().unwrap();
        assert_eq!(bytes, [[0; BLOCK], [3; BLOCK], [0; BLOCK], [0; BLOCK], [4; BLOCK]].concat());
        assert_eq!(bytes, volume.read_blocks(&pool, first, 5).unwrap());
        assert_eq!(volume.read_private_export_blocks(first, 5, false).unwrap(), Some(bytes));
        for standalone in [false, true] {
            assert!(volume.read_private_export_blocks(first - 1, 6, standalone).unwrap().is_none());
        }
    }

    #[test]
    fn prepared_volume_read_across_leaves_checks_both_dirty_ranges() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        let bytes = [[1; BLOCK], [2; BLOCK], [3; BLOCK], [4; BLOCK]].concat();
        volume.write_blocks(&pool, boundary - 2, &bytes).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, boundary + 1, &[5; BLOCK]).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 1, 2).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[2; BLOCK], [3; BLOCK]].concat());
        let read = volume.prepare_local_export_read(&pool, boundary - 1, 3).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[2; BLOCK], [3; BLOCK], [5; BLOCK]].concat());
        volume.zero_blocks(&pool, boundary - 1, 1).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 2, 3).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[1; BLOCK], [0; BLOCK], [3; BLOCK]].concat());
        let read = volume.prepare_local_export_read(&pool, boundary - 2, 4).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[1; BLOCK], [0; BLOCK], [3; BLOCK], [5; BLOCK]].concat());
        assert!(volume.prepare_local_export_read(&pool, boundary - 1, 2).unwrap().is_none());
        assert_eq!(volume.read_blocks(&pool, boundary - 1, 2).unwrap(), [[0; BLOCK], [3; BLOCK]].concat());
        volume.write_blocks(&pool, boundary - 2, &[6; BLOCK]).unwrap();
        assert!(volume.prepare_local_export_read(&pool, boundary - 2, 3).unwrap().is_none());
        assert_eq!(volume.read_blocks(&pool, boundary - 2, 3).unwrap(), [[6; BLOCK], [0; BLOCK], [3; BLOCK]].concat());
    }

    #[test]
    fn prepared_volume_read_across_leaves_joins_up_to_two_hole_blocks() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let boundary = u64::from(BLOCKS);
        volume.write_blocks(&pool, boundary - 1, &[1; BLOCK]).unwrap();
        volume.write_blocks(&pool, boundary + 1, &[2; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 1, 3).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[1; BLOCK], [0; BLOCK], [2; BLOCK]].concat());
        assert!(volume.prepare_local_export_read(&pool, boundary - 1, 2).unwrap().is_none());

        volume.write_blocks(&pool, boundary, &[5; BLOCK]).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 1, 3).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[1; BLOCK], [5; BLOCK], [2; BLOCK]].concat());
        volume.write_blocks(&pool, boundary + 1, &[6; BLOCK]).unwrap();
        assert!(volume.prepare_local_export_read(&pool, boundary - 1, 3).unwrap().is_none());
        assert_eq!(volume.read_blocks(&pool, boundary - 1, 3).unwrap(), [[1; BLOCK], [5; BLOCK], [6; BLOCK]].concat());
        volume.zero_blocks(&pool, boundary, 1).unwrap();

        volume.write_blocks(&pool, boundary - 2, &[3; BLOCK]).unwrap();
        volume.zero_blocks(&pool, boundary - 1, 1).unwrap();
        volume.flush(&mut pool).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 2, 4).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[3; BLOCK], [0; BLOCK], [0; BLOCK], [6; BLOCK]].concat());
        volume.write_blocks(&pool, boundary - 1, &[7; BLOCK]).unwrap();
        volume.write_blocks(&pool, boundary, &[8; BLOCK]).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 2, 4).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[3; BLOCK], [7; BLOCK], [8; BLOCK], [6; BLOCK]].concat());
        volume.zero_blocks(&pool, boundary - 1, 1).unwrap();
        volume.write_blocks(&pool, boundary, &[4; BLOCK]).unwrap();
        volume.flush(&mut pool).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 2, 3).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[3; BLOCK], [0; BLOCK], [4; BLOCK]].concat());
        volume.write_blocks(&pool, boundary - 1, &[7; BLOCK]).unwrap();
        let read = volume.prepare_local_export_read(&pool, boundary - 2, 3).unwrap().unwrap();
        assert_eq!(read.read().unwrap().unwrap(), [[3; BLOCK], [7; BLOCK], [4; BLOCK]].concat());
    }

    #[test]
    fn standalone_clean_flush_waits_through_drain_and_reopens_after_withdrawal() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "reader", 5);
        create_volume(&mut pool, "guard", 6);
        let mut reader = pool.open_volume_export("reader").unwrap();
        let guard = pool.open_volume_export("guard").unwrap();
        reader.write_blocks(&pool, 0, &[7; BLOCK]).unwrap();
        reader.flush(&mut pool).unwrap();
        assert!(!guard.clean_flush_waits_for_checkpoint(&pool));
        let pin = reader.prepare_volume_map_read(&pool, 1, 1, true).unwrap().unwrap();
        let admission = pool.standalone_checkpoint_admission();
        let turn = admission.reserve().unwrap();
        assert!(pool.standalone_checkpoint_pins_active());
        assert!(guard.clean_flush_waits_for_checkpoint(&pool));
        drop(pin);
        assert!(guard.clean_flush_waits_for_checkpoint(&pool));
        drop(turn);
        assert!(!guard.clean_flush_waits_for_checkpoint(&pool));

        reader.write_blocks(&pool, 0, &[8; BLOCK]).unwrap();
        let _turn = admission.reserve().unwrap();
        assert!(!reader.clean_flush_waits_for_checkpoint(&pool));
    }

    #[test]
    fn standalone_block_read_shares_member_pins_and_preserves_guarded_results() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "first", 5);
        create_volume(&mut pool, "second", 6);
        let mut first = pool.open_volume_export("first").unwrap();
        let mut second = pool.open_volume_export("second").unwrap();
        for (volume, byte) in [(&mut first, 0x31), (&mut second, 0x52)] {
            volume.write_blocks(&pool, 0, &[byte; BLOCK]).unwrap();
            volume.flush(&mut pool).unwrap();
        }

        let LocalExportBlockRead::Detached(a) =
            first.prepare_local_export_block_read(&pool, 0).unwrap()
        else {
            panic!("first export did not obtain a shared member pin");
        };
        let LocalExportBlockRead::Detached(b) =
            second.prepare_local_export_block_read(&pool, 0).unwrap()
        else {
            panic!("second export did not obtain a shared member pin");
        };
        let LocalExportBlockRead::Complete(guarded) =
            first.prepare_local_export_block_read(&pool, 0).unwrap()
        else {
            panic!("third read exceeded the shared member pin limit");
        };
        assert_eq!(guarded, [0x31; BLOCK]);
        assert_eq!(a.read().unwrap().unwrap(), [0x31; BLOCK]);
        assert_eq!(b.read().unwrap().unwrap(), [0x52; BLOCK]);

        for block in [1, u64::from(BLOCKS)] {
            let reads = || pool.pool().stats().total_read_ops;
            let before = reads();
            let ordinary = first.read_blocks(&pool, block, 1).unwrap();
            let cost = reads() - before;
            let before = reads();
            let LocalExportBlockRead::Complete(bytes) =
                first.prepare_local_export_block_read(&pool, block).unwrap()
            else {
                panic!("hole should finish from its authenticated selection");
            };
            assert_eq!(bytes, ordinary);
            assert_eq!(bytes, [0; BLOCK]);
            assert_eq!(reads() - before, cost);
        }

        first.write_blocks(&pool, 0, &[0x73; BLOCK]).unwrap();
        let LocalExportBlockRead::Complete(dirty) =
            first.prepare_local_export_block_read(&pool, 0).unwrap()
        else {
            panic!("dirty leaf should use the existing guarded overlay");
        };
        assert_eq!(dirty, [0x73; BLOCK]);
    }

    #[test]
    fn prepared_committed_reads_share_two_pins_and_keep_the_exact_old_root() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut first = pool.open_volume_export("vol").unwrap();
        first.write_blocks(&pool, 0, &[0x31; BLOCK]).unwrap();
        first.flush(&mut pool).unwrap();
        drop(first);

        let prepare = |pool: &PoolRuntime| {
            pool.open_volume("vol")
                .unwrap()
                .prepare_committed_block_read(pool, 0)
                .unwrap()
        };
        let detached = |pool: &PoolRuntime| match prepare(pool) {
            CommittedVolumeBlockRead::Detached(read) => read,
            CommittedVolumeBlockRead::Locked(_) | CommittedVolumeBlockRead::Complete(_) => {
                panic!("singleton committed read was not detachable with a free pin")
            }
        };
        let a = detached(&pool);
        let b = detached(&pool);
        let CommittedVolumeBlockRead::Complete(fallback) = prepare(&pool) else {
            panic!("third committed read exceeded the shared member pin limit");
        };
        assert_eq!(fallback, [0x31; BLOCK]);

        let mut next = pool.open_volume_export("vol").unwrap();
        next.write_blocks(&pool, 0, &[0x52; BLOCK]).unwrap();
        next.flush(&mut pool).unwrap();
        drop(next);

        assert_eq!(a.read().unwrap().unwrap(), [0x31; BLOCK]);
        assert_eq!(detached(&pool).read().unwrap().unwrap(), [0x52; BLOCK]);
        assert_eq!(b.read().unwrap().unwrap(), [0x31; BLOCK]);
    }

    #[test]
    fn prepared_committed_holes_complete_without_a_payload_pin() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut writer = pool.open_volume_export("vol").unwrap();
        writer.write_blocks(&pool, 0, &[0x31; BLOCK]).unwrap();
        writer.flush(&mut pool).unwrap();
        drop(writer);

        for block in [1, u64::from(BLOCKS)] {
            let volume = pool.open_volume("vol").unwrap();
            let reads = || pool.pool().stats().total_read_ops;
            let before = reads();
            let ordinary = volume.read_blocks(&pool, block, 1).unwrap();
            let ordinary_reads = reads() - before;
            assert!(ordinary_reads > 0);
            let before = reads();
            let (offset, len) = volume.read_bounds(block, 1).unwrap();
            assert!(volume.prepare_read_plan(&pool, offset, len, false).unwrap().is_none());
            // The old immediate fallback paid for this selection and then
            // called read_blocks, which read the same map a second time.
            assert_eq!(reads() - before, ordinary_reads);
            let before = reads();
            let CommittedVolumeBlockRead::Complete(bytes) =
                volume.prepare_committed_block_read(&pool, block).unwrap()
            else {
                panic!("authenticated hole must complete under the same owner");
            };
            assert_eq!(bytes, ordinary);
            assert_eq!(bytes, [0; BLOCK]);
            assert_eq!(reads() - before, ordinary_reads);
        }
    }

    #[test]
    fn prepared_volume_read_checks_only_requested_blocks() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut pool = runtime(dir.path());
        create_volume(&mut pool, "vol", 5);
        let mut volume = pool.open_volume_export("vol").unwrap();
        let second = u64::from(BLOCKS);
        let data = [1; 8 * BLOCK];
        volume.write_blocks(&pool, 0, &data).unwrap();
        volume.write_blocks(&pool, second, &data).unwrap();
        volume.flush(&mut pool).unwrap();
        volume.write_blocks(&pool, 4, &[2; BLOCK]).unwrap();
        volume.zero_blocks(&pool, 0, 1).unwrap();

        for start in [1, second] {
            let plan = volume.prepare_local_export_read(&pool, start, 3).unwrap().unwrap();
            assert_eq!(plan.read().unwrap().unwrap(), data[..3 * BLOCK]);
        }
        let leading_zero = volume.prepare_local_export_read(&pool, 0, 3).unwrap().unwrap();
        assert_eq!(leading_zero.read().unwrap().unwrap(), [[0; BLOCK], [1; BLOCK], [1; BLOCK]].concat());
        let trailing_data = volume.prepare_local_export_read(&pool, 2, 3).unwrap().unwrap();
        assert_eq!(trailing_data.read().unwrap().unwrap(), [[1; BLOCK], [1; BLOCK], [2; BLOCK]].concat());
        let interior_data = volume.prepare_local_export_read(&pool, 3, 3).unwrap().unwrap();
        assert_eq!(interior_data.read().unwrap().unwrap(), [[1; BLOCK], [2; BLOCK], [1; BLOCK]].concat());
        let pair = volume.prepare_local_export_read(&pool, 0, 5).unwrap().unwrap();
        assert_eq!(pair.read().unwrap().unwrap(), [[0; BLOCK], [1; BLOCK], [1; BLOCK], [1; BLOCK], [2; BLOCK]].concat());
        assert!(volume.prepare_local_export_read(&pool, 4, 5).unwrap().is_none());
        assert_eq!(volume.read_blocks(&pool, 4, 5).unwrap(), [[2; BLOCK], [1; BLOCK], [1; BLOCK], [1; BLOCK], [0; BLOCK]].concat());
        let leading_data = volume.prepare_local_export_read(&pool, 4, 3).unwrap().unwrap();
        assert_eq!(leading_data.read().unwrap().unwrap(), [[2; BLOCK], [1; BLOCK], [1; BLOCK]].concat());
        assert_eq!(volume.read_blocks(&pool, 0, 1).unwrap(), [0; BLOCK]);
        assert_eq!(volume.read_blocks(&pool, 4, 1).unwrap(), [2; BLOCK]);
        volume.zero_blocks(&pool, 4, 1).unwrap();
        let interior_zero = volume.prepare_local_export_read(&pool, 3, 3).unwrap().unwrap();
        assert_eq!(interior_zero.read().unwrap().unwrap(), [[1; BLOCK], [0; BLOCK], [1; BLOCK]].concat());
        volume.write_blocks(&pool, 2, &[3; BLOCK]).unwrap();
        let triple = volume.prepare_local_export_read(&pool, 0, 5).unwrap().unwrap();
        assert_eq!(triple.read().unwrap().unwrap(), [[0; BLOCK], [1; BLOCK], [3; BLOCK], [1; BLOCK], [0; BLOCK]].concat());
        volume.write_blocks(&pool, 3, &[4; BLOCK]).unwrap();
        assert!(volume.prepare_local_export_read(&pool, 0, 5).unwrap().is_none());
        assert!(volume.prepare_local_export_read(&pool, 2, 3).unwrap().is_none());
        assert_eq!(volume.read_blocks(&pool, 0, 5).unwrap(), [[0; BLOCK], [1; BLOCK], [3; BLOCK], [4; BLOCK], [0; BLOCK]].concat());
    }

    #[test]
    fn classified_bounded_local_volume_write_checks_all_mask_words() {
        use volume_ranges::BLOCK;
        let mut bytes = vec![0; 257 * BLOCK];
        for block in [0, 63, 65, 127, 128, 191, 193, 255] {
            bytes[(block + 1) * BLOCK - 1] = 1;
        }
        for count in [65, 128, 129, 192, 256, 257] {
            let payload = &bytes[..count * BLOCK];
            let classified = ClassifiedVolumeWrite::classify_bounded_local(payload);
            let guarded = ClassifiedVolumeWrite { payload, nonzero: None, preserve_mapped_zeroes: false };
            assert_eq!(classified.nonzero.is_some(), count <= 256);
            assert!(ClassifiedVolumeWrite::classify(payload).nonzero.is_none());
            for block in 0..count {
                assert_eq!(classified.block(block * BLOCK), guarded.block(block * BLOCK));
            }
        }
    }

    #[test]
    fn classified_volume_write_agrees_with_guarded_scan() {
        use volume_ranges::BLOCK;
        let mut bytes = vec![0; 65 * BLOCK];
        bytes[BLOCK - 1] = 1;
        bytes[15 * BLOCK] = 2;
        bytes[16 * BLOCK + 1] = 3;
        bytes[64 * BLOCK - 1] = 4;
        bytes[65 * BLOCK - 1] = 5;
        for (blocks, mask) in [(16, Some(0x8001)), (17, Some(0x18001)),
                               (64, Some(0x8000_0000_0001_8001)), (65, None)] {
            let payload = &bytes[..blocks * BLOCK];
            let staged = ClassifiedVolumeWrite::classify(payload);
            let inline = ClassifiedVolumeWrite { payload, nonzero: None, preserve_mapped_zeroes: false };
            assert_eq!(staged.nonzero, mask.map(|low| [low, 0, 0, 0]));
            for block in 0..blocks {
                assert_eq!(staged.block(block * BLOCK), inline.block(block * BLOCK));
            }
        }
    }

    #[test]
    fn prepared_committed_flat_map_preserves_untouched_leaf_and_refuses_stale_capture() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 6);
        let stride = u64::from(BLOCKS);
        let mut seed = owner.open_volume("vol").unwrap();
        for (start, byte) in [(0, 1), (stride, 2), (2 * stride, 3)] {
            seed.write_blocks(&owner, start, &[byte; BLOCK]).unwrap();
        }
        seed.flush(&mut owner).unwrap();

        let mut live = owner.open_volume("vol").unwrap();
        let mut stale = owner.open_volume("vol").unwrap();
        stale.write_blocks(&owner, stride, &[9; BLOCK]).unwrap();
        let captured = stale.capture_local_flush_map(&owner).unwrap();
        live.zero_blocks(&owner, 0, 1).unwrap();
        live.write_blocks(&owner, 2 * stride, &[4; BLOCK]).unwrap();
        let prepared = live.capture_local_flush_map(&owner).unwrap().prepare().unwrap();
        assert!(matches!(prepared.prepared.successor, PreparedVolumeSuccessor::Ready(_)));
        prepared.flush(&mut owner).unwrap();
        let selected = owner.dataset_root(id).unwrap();
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(captured.prepare().unwrap().flush(&mut owner),
            Err(PoolRuntimeError::StaleVolumeHandle(stale_id)) if stale_id == id));
        assert_eq!(owner.dataset_root(id).unwrap(), selected);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);

        let owner = reopen(owner);
        let live = owner.open_volume("vol").unwrap();
        for (start, byte) in [(0, 0), (stride, 2), (2 * stride, 4)] {
            assert_eq!(live.read_blocks(&owner, start, 2).unwrap(), [[byte; BLOCK], [0; BLOCK]].concat());
        }
    }

    #[test]
    fn prepared_pair_declines_when_a_root_or_child_birth_changes() {
        for level in [0, 1, 2, 3, 4] {
            check_pair_flush_after_map_replacement(level);
        }
    }

    fn check_pair_flush_after_map_replacement(level: u8) {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let boundary = (1_u64 << (8 * level)) * u64::from(BLOCKS);
        let capacity = (boundary + 1) * BLOCK as u64;
        // At level three, diverge only at the bottom, within the four-node
        // budget. The level-two case takes two entirely separate paths.
        let split = match level {
            2 => Some(boundary),
            3 => Some(256 * u64::from(BLOCKS)),
            _ => None,
        };
        let ids = [DatasetId::from_bytes([5; 16]), DatasetId::from_bytes([6; 16])];
        for (name, id) in ["left", "right"].into_iter().zip(ids) {
            owner.create_volume(name, id, capacity, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        }
        let mut left = owner.open_volume_export("left").unwrap();
        let mut right = owner.open_volume_export("right").unwrap();
        for volume in [&mut left, &mut right] {
            assert_eq!(volume.root.geometry.map_level(), level);
            volume.write_blocks(&owner, 0, &[1; BLOCK]).unwrap();
        }
        if let Some(split) = split {
            right.write_blocks(&owner, split, &[3; BLOCK]).unwrap();
        }
        for volume in [&mut left, &mut right] {
            volume.flush(&mut owner).unwrap();
            volume.write_blocks(&owner, 0, &[2; BLOCK]).unwrap();
        }
        if let Some(split) = split {
            right.write_blocks(&owner, split, &[4; BLOCK]).unwrap();
        }
        assert!(owner.can_protect_ordinary_root());
        let left_read = left.pin_local_flush_map(&owner).unwrap().unwrap();
        let right_read = right.pin_local_flush_map(&owner).unwrap().unwrap();
        let left_read = left_read.read().unwrap();
        let right_read = right_read.read().unwrap();
        assert_eq!(left_read.children.len(), usize::from(level));
        assert_eq!(right_read.children.len(), if split.is_some() { 4 } else { usize::from(level) });
        let key = right_read.children.iter().rev().find(|(_, node)| node.level == 0)
            .map_or(right_read.predecessor.key, |(reference, _)| reference.object_key);
        let first = left_read.prepare(&mut left).unwrap();
        let mut right = right.park_standalone_flush(false);
        let second = right.prepare(Some(right_read)).unwrap();
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, key, b"other bytes").unwrap();
        let roots = ids.map(|id| owner.dataset_root(id).unwrap());
        let frontier = owner.pool().raw_member_next_records();
        let PreparedStandalonePair::Declined(Some(first)) = first.try_flush_standalone_pair(second, &mut owner).unwrap() else {
            panic!("the still-current leader should retain its prepared successor");
        };
        assert_eq!(ids.map(|id| owner.dataset_root(id).unwrap()), roots);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(first.volume.dirty_ranges.len(), 1);
        assert_eq!(right.volume().dirty_ranges.len(), 1 + usize::from(split.is_some()));
        assert!(right.returned.is_none());
        first.flush_standalone(&mut owner).unwrap();
        assert_eq!(left.read_blocks(&owner, 0, 1).unwrap(), [2; BLOCK]);
    }

    #[test]
    fn prepared_pair_returned_follower_rechecks_its_birth() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let left_id = create_volume(&mut owner, "left", 5);
        let right_id = create_volume(&mut owner, "right", 6);
        let mut left = owner.open_volume_export("left").unwrap();
        let mut right = owner.open_volume_export("right").unwrap();
        for volume in [&mut left, &mut right] {
            volume.write_blocks(&owner, 0, &[1; BLOCK]).unwrap();
            volume.flush(&mut owner).unwrap();
            volume.write_blocks(&owner, 0, &[2; BLOCK]).unwrap();
        }
        let [Some(left_read), Some(right_read)] = left.pin_local_flush_map_pair(&right, &owner).unwrap().read() else {
            panic!("both maps fit the shared pin");
        };
        let left_key = left_read.predecessor.key;
        let right_key = right_read.predecessor.key;
        let first = left.prepare_local_flush().unwrap().with_read_map(left_read).unwrap();
        let mut parked = right.park_standalone_flush(true);
        let second = parked.prepare(Some(right_read)).unwrap();
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, left_key, b"other bytes").unwrap();
        let roots = [left_id, right_id].map(|id| owner.dataset_root(id).unwrap());
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(first.try_flush_standalone_pair(second, &mut owner).unwrap(),
                         PreparedStandalonePair::Declined(None)));
        assert_eq!([left_id, right_id].map(|id| owner.dataset_root(id).unwrap()), roots);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        let mut slot = None;
        let follower = parked.restore(&mut slot).expect("current follower pack");
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, right_key, b"other bytes").unwrap();
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(follower.flush_standalone(&mut owner), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(owner.dataset_root(right_id).unwrap(), roots[1]);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(slot.unwrap().dirty_ranges.len(), 1);
    }

    #[test]
    fn prepared_committed_flat_map_rereads_a_changed_birth_before_publication() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 6);
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &[1; BLOCK]).unwrap();
        volume.write_blocks(&owner, u64::from(BLOCKS), &[2; BLOCK]).unwrap();
        volume.flush(&mut owner).unwrap();
        volume.write_blocks(&owner, 0, &[3; BLOCK]).unwrap();
        let pinned = volume.pin_local_flush_map(&owner).unwrap().expect("raw flat map");
        let read = pinned.read().expect("checked map read");
        let key = read.predecessor.key;
        let original = owner.pool().raw_receipt_identity(DeviceIoClass::Data, key).unwrap();
        let prepared = read.prepare(&mut volume).unwrap();
        // Publish a different, receipted payload at the same key without
        // changing the selected volume root. Its original digest still binds.
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, key, b"other bytes").unwrap();
        assert_ne!(owner.pool().raw_receipt_identity(DeviceIoClass::Data, key), Some(original));
        let root = owner.dataset_root(id).unwrap();
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(prepared.flush(&mut owner), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(owner.dataset_root(id).unwrap(), root);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(volume.dirty_ranges.len(), 1);
    }

    #[test]
    fn prepared_committed_two_branches_reread_a_changed_second_child_before_publication() {
        for (level, split) in [(1, 1), (2, 2), (3, 1), (4, 1), (4, 2), (5, 1), (5, 2), (5, 3), (5, 4), (5, 5)] {
            check_flush_after_bottom_replacement(level, split, false);
        }
    }

    #[test]
    fn prepared_committed_serial_mirror_flush_uses_the_two_path_budget() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
        for image in &images {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                .set_len(32 << 20).unwrap();
        }
        let mut pool = PoolRuntime::open_block_devices(
            dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        ).unwrap();
        let boundary = 1_u64 << 60;
        let start = boundary / BLOCK as u64 - 1;
        pool.create_volume("vol", DatasetId::from_bytes([6; 16]), boundary + 2 * BLOCK as u64,
                           Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = pool.open_volume_export("vol").unwrap();
        for (block, byte) in [(0, 5), (start, 1), (start + 1, 2)] {
            volume.write_blocks(&pool, block, &[byte; BLOCK]).unwrap();
        }
        volume.flush_standalone(&mut pool).unwrap();
        let update = [[3; BLOCK], [4; BLOCK]].concat();
        volume.write_blocks(&pool, start, &update).unwrap();
        assert!(volume.can_offer_standalone_flush_pair());
        let read = volume.pin_coupled_local_flush_map(&pool).unwrap().unwrap().read().unwrap();
        assert_eq!(read.children.len(), PreparedMemberNodeWalk::MAX_TWO_PATH_FLUSH_DESCENDANTS);
        read.prepare(&mut volume).unwrap().flush_standalone(&mut pool).unwrap();
        assert_eq!(volume.read_blocks(&pool, start, 2).unwrap(), update);
        assert_eq!(volume.read_blocks(&pool, 0, 1).unwrap(), [5; BLOCK]);

        volume.write_blocks(&pool, start, &[[1; BLOCK], [2; BLOCK]].concat()).unwrap();
        volume.write_blocks(&pool, 0, &[6; BLOCK]).unwrap();
        assert!(!volume.can_offer_standalone_flush_pair());
        assert!(volume.pin_coupled_local_flush_map(&pool).unwrap().is_none());
    }

    #[test]
    fn prepared_committed_standalone_flush_uses_the_full_walk_budget() {
        for (level, split) in [(3, 2), (4, 1), (4, 2), (5, 2), (5, 3), (5, 4), (5, 5)] {
            check_flush_after_bottom_replacement(level, split, true);
        }
    }

    fn check_flush_after_bottom_replacement(level: u8, split: u8, standalone: bool) {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([6; 16]);
        let other_branch = (1_u64 << (8 * split)) * u64::from(BLOCKS);
        let capacity = ((1_u64 << (8 * level)) * u64::from(BLOCKS) + 2) * BLOCK as u64;
        owner.create_volume(
            "vol", id, capacity, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        for (block, byte) in [(0, 1), (other_branch, 2)] {
            volume.write_blocks(&owner, block, &[byte; BLOCK]).unwrap();
        }
        volume.flush(&mut owner).unwrap();
        volume.write_blocks(&owner, 0, &[3; BLOCK]).unwrap();
        volume.write_blocks(&owner, other_branch, &[4; BLOCK]).unwrap();
        let read = volume.pin_local_flush_map(&owner).unwrap().unwrap().read().unwrap();
        assert_eq!(read.children.len(), usize::from(level + split));
        let mut bottom = read.children.iter().filter(|(_, node)| node.level == 0);
        let left = bottom.next().unwrap().0.object_key;
        let child = bottom.next().unwrap().0.object_key;
        assert_ne!(left, child);
        let left_birth = owner.pool().raw_receipt_identity(DeviceIoClass::Data, left).unwrap();
        let parent = read.predecessor.key;
        let parent_birth = owner.pool().raw_receipt_identity(DeviceIoClass::Data, parent).unwrap();
        let prepared = read.prepare(&mut volume).unwrap();
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, child, b"other bytes").unwrap();
        assert_eq!(owner.pool().raw_receipt_identity(DeviceIoClass::Data, parent), Some(parent_birth));
        assert_eq!(owner.pool().raw_receipt_identity(DeviceIoClass::Data, left), Some(left_birth));
        let root = owner.dataset_root(id).unwrap();
        let frontier = owner.pool().raw_member_next_records();
        let result = if standalone { prepared.flush_standalone(&mut owner) } else { prepared.flush(&mut owner) };
        assert!(matches!(result, Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(owner.dataset_root(id).unwrap(), root);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(volume.dirty_ranges.len(), 2);
    }

    #[test]
    fn prepared_committed_mounted_deep_flush_caps_descendants() {
        use volume_ranges::{BLOCK, BLOCKS};
        for level in [4_u8, 5] {
            let dir = tempfile::tempdir().unwrap();
            let mut owner = runtime(dir.path());
            let id = DatasetId::from_bytes([6; 16]);
            let capacity = ((1_u64 << (8 * level)) * u64::from(BLOCKS) + 1) * BLOCK as u64;
            let second_prefix = (1_u64 << (8 * level.saturating_sub(1))) * u64::from(BLOCKS);
            owner.create_volume("vol", id, capacity, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
            let mut volume = owner.open_volume("vol").unwrap();
            volume.write_blocks(&owner, 0, &[1; BLOCK]).unwrap();
            volume.flush(&mut owner).unwrap();
            volume.write_blocks(&owner, 0, &[2; BLOCK]).unwrap();
            let read = volume.pin_local_flush_map(&owner).unwrap().unwrap().read().unwrap();
            assert_eq!(read.children.len(), usize::from(level));
            let bottom = read.children.iter().find(|(_, node)| node.level == 0).unwrap().0.object_key;
            let prepared = read.prepare(&mut volume).unwrap();
            owner.pool_mut().put_with_receipt(DeviceIoClass::Data, bottom, b"other bytes").unwrap();
            let root = owner.dataset_root(id).unwrap();
            let frontier = owner.pool().raw_member_next_records();
            assert!(matches!(prepared.flush(&mut owner), Err(PoolRuntimeError::CorruptRoot(_))));
            assert_eq!(owner.dataset_root(id).unwrap(), root);
            assert_eq!(owner.pool().raw_member_next_records(), frontier);
            assert_eq!(volume.dirty_ranges.len(), 1);
            volume.write_blocks(&owner, second_prefix, &[3; BLOCK]).unwrap();
            assert_eq!(volume.can_capture_local_flush_map(), level == 4);
            assert!(volume.can_pin_two_path_flush_map());
            assert!(volume.pin_local_flush_map(&owner).unwrap().is_some());
        }
    }

    #[test]
    fn prepared_committed_deepest_flush_rechecks_one_standalone_path() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([6; 16]);
        owner.create_volume("vol", id, (1_u64 << 60) + BLOCK as u64, Vec::new(),
                            DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = owner.open_volume_export("vol").unwrap();
        volume.write_blocks(&owner, 0, &[1; BLOCK]).unwrap();
        volume.flush(&mut owner).unwrap();
        volume.write_blocks(&owner, 0, &[2; BLOCK]).unwrap();
        let read = volume.pin_local_flush_map(&owner).unwrap().unwrap().read().unwrap();
        assert_eq!(read.children.len(), 5);
        let bottom = read.children.iter().find(|(_, node)| node.level == 0).unwrap().0.object_key;
        let prepared = read.prepare(&mut volume).unwrap();
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, bottom, b"other bytes").unwrap();
        let root = owner.dataset_root(id).unwrap();
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(prepared.flush_standalone(&mut owner), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(owner.dataset_root(id).unwrap(), root);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(volume.dirty_ranges.len(), 1);
        volume.write_blocks(&owner, 256 * 256 * 256 * 256 * u64::from(BLOCKS), &[3; BLOCK]).unwrap();
        assert!(!volume.can_capture_local_flush_map());
        assert!(volume.can_offer_standalone_flush_pair());
        assert!(volume.pin_local_flush_map(&owner).unwrap().is_some());
        volume.write_blocks(&owner, 256 * u64::from(BLOCKS), &[4; BLOCK]).unwrap();
        assert!(volume.pin_local_flush_map(&owner).unwrap().is_none());
    }

    #[test]
    fn prepared_committed_mounted_flush_counts_shared_ancestors_at_maximum_budget() {
        use volume_ranges::{BLOCK, BLOCKS};
        let branch = 256 * u64::from(BLOCKS);
        for level in [4, 5] {
            let dir = tempfile::tempdir().unwrap();
            let mut owner = runtime(dir.path());
            let id = DatasetId::from_bytes([6; 16]);
            owner.create_volume("vol", id, (1 << (20 + 8 * level)) + BLOCK as u64, Vec::new(),
                                DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
            let mut volume = owner.open_volume_export("vol").unwrap();
            assert_eq!(volume.root.geometry.map_level(), level);
            for start in [0, branch, 2 * branch] {
                volume.write_blocks(&owner, start, &[1; BLOCK]).unwrap();
            }
            volume.flush(&mut owner).unwrap();
            for start in [0, branch, 2 * branch] {
                volume.write_blocks(&owner, start, &[2; BLOCK]).unwrap();
            }
            let pin = volume.pin_local_flush_map(&owner).unwrap();
            let read = pin.unwrap().read().unwrap();
            assert_eq!(read.children.len(), usize::from(level + 2));
            assert_eq!(read.children.iter().filter(|(_, node)| node.level == 0).count(), 3);
            read.prepare(&mut volume).unwrap().flush(&mut owner).unwrap();
            drop(volume);
            let after = owner.open_volume_export("vol").unwrap();
            for start in [0, branch, 2 * branch] {
                assert_eq!(after.read_blocks(&owner, start, 1).unwrap(), vec![2; BLOCK]);
            }
        }
    }

    #[test]
    fn prepared_committed_three_level_flush_counts_parents_and_rechecks_last_child() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([6; 16]);
        let branch = 256 * 256 * u64::from(BLOCKS);
        owner.create_volume("vol", id, 5 * branch * BLOCK as u64, Vec::new(),
                            DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = owner.open_volume_export("vol").unwrap();
        assert_eq!(volume.root.geometry.map_level(), 2);
        for start in [0, branch, 2 * branch] {
            volume.write_blocks(&owner, start, &[1; BLOCK]).unwrap();
        }
        volume.flush(&mut owner).unwrap();
        for start in [0, branch, 2 * branch] {
            volume.write_blocks(&owner, start, &[2; BLOCK]).unwrap();
        }
        let read = volume.pin_local_flush_map(&owner).unwrap().unwrap().read().unwrap();
        assert_eq!(read.children.len(), 6);
        let bottom = read.children.last().filter(|(_, node)| node.level == 0).unwrap().0.object_key;
        let prepared = read.prepare(&mut volume).unwrap();
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, bottom, b"other bytes").unwrap();
        let root = owner.dataset_root(id).unwrap();
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(prepared.flush_standalone(&mut owner), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(owner.dataset_root(id).unwrap(), root);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(volume.dirty_ranges.len(), 3);
        volume.write_blocks(&owner, 3 * branch, &[3; BLOCK]).unwrap();
        assert!(volume.can_capture_local_flush_map());
        assert!(volume.pin_local_flush_map(&owner).unwrap().is_some());
        volume.write_blocks(&owner, 4 * branch, &[4; BLOCK]).unwrap();
        assert!(volume.pin_local_flush_map(&owner).unwrap().is_none());
    }

    #[test]
    fn prepared_committed_bounded_bottom_flush_rechecks_the_last_node() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([6; 16]);
        let branch = 256 * u64::from(BLOCKS);
        owner.create_volume("vol", id, (9 * branch + 1) * BLOCK as u64, Vec::new(),
                            DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = owner.open_volume_export("vol").unwrap();
        for start in (0..8).map(|i| i * branch) {
            volume.write_blocks(&owner, start, &[1; BLOCK]).unwrap();
        }
        volume.flush(&mut owner).unwrap();
        for start in (0..8).map(|i| i * branch) {
            volume.write_blocks(&owner, start, &[2; BLOCK]).unwrap();
        }
        let read = volume.pin_local_flush_map(&owner).unwrap().unwrap().read().unwrap();
        assert_eq!(read.children.len(), 8);
        let last = read.children[7].0.object_key;
        let prepared = read.prepare(&mut volume).unwrap();
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, last, b"other bytes").unwrap();
        let root = owner.dataset_root(id).unwrap();
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(prepared.flush_standalone(&mut owner), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(owner.dataset_root(id).unwrap(), root);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(volume.dirty_ranges.len(), 8);
        volume.write_blocks(&owner, 8 * branch, &[3; BLOCK]).unwrap();
        assert!(volume.pin_local_flush_map(&owner).unwrap().is_none());
    }

    #[test]
    fn prepared_committed_deepest_flush_rechecks_both_bottom_nodes() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([6; 16]);
        owner.create_volume("vol", id, (1_u64 << 60) + BLOCK as u64, Vec::new(),
                            DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        let mut volume = owner.open_volume_export("vol").unwrap();
        let split = (1_u64 << 60) / BLOCK as u64;
        volume.write_blocks(&owner, split - 1, &[[1; BLOCK], [2; BLOCK]].concat()).unwrap();
        volume.flush(&mut owner).unwrap();
        let bytes = [[3; BLOCK], [4; BLOCK]].concat();
        volume.write_blocks(&owner, split - 1, &bytes).unwrap();
        let prepared = volume.prepare_local_flush().unwrap();
        let read = prepared.pin_map(&owner).unwrap().unwrap().read().unwrap();
        assert_eq!(read.children.len(), 10);
        let mut bottoms = read.children.iter().filter(|(_, node)| node.level == 0);
        let right = bottoms.nth(1).expect("second bottom node").0.object_key;
        assert!(bottoms.next().is_none());
        let prepared = prepared.with_read_map(read).unwrap();
        owner.pool_mut().put_with_receipt(DeviceIoClass::Data, right, b"other bytes").unwrap();
        let root = owner.dataset_root(id).unwrap();
        let frontier = owner.pool().raw_member_next_records();
        assert!(matches!(prepared.flush_standalone(&mut owner), Err(PoolRuntimeError::CorruptRoot(_))));
        assert_eq!(owner.dataset_root(id).unwrap(), root);
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(volume.dirty_ranges.len(), 2);
    }

    #[test]
    fn prepared_first_four_level_map_bounds_encoding() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let radix = 256 * VOLUME_CHUNK_SIZE as u64;
        let boundary = radix * 256 * 256;
        owner.create_volume(
            "vol", DatasetId::from_bytes([6; 16]), 2 * boundary + BLOCK as u64, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.geometry.map_level(), 3);
        assert!(volume.root.map_root.is_none());
        let blocks = boundary / BLOCK as u64;
        for block in [0, radix / BLOCK as u64, blocks - 1, blocks] {
            volume.write_blocks(&owner, block, &[3; BLOCK]).unwrap();
        }
        assert!(matches!(volume.prepare_local_flush().unwrap().prepared.successor,
            PreparedVolumeSuccessor::Leaves(edits) if edits.len() == 4));

        // Move one of the four leaf edits to a path sharing three prefixes.
        let mut volume = owner.open_volume("vol").unwrap();
        let positions = [0, u64::from(BLOCKS), blocks - 1, blocks];
        for block in positions {
            volume.write_blocks(&owner, block, &[2; BLOCK]).unwrap();
        }
        let mut guarded = Vec::new();
        let generation = next_generation(volume.root.generation).unwrap();
        let expected = volume.prepare_volume_write(&owner, generation, &mut guarded).unwrap();
        let prepared = volume.prepare_local_flush().unwrap();
        assert!(matches!(&prepared.prepared.successor,
            PreparedVolumeSuccessor::Ready(encoded) if encoded.root.map_root == expected));
        assert_eq!(prepared.prepared.objects, guarded);
        prepared.flush(&mut owner).unwrap();

        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.map_root, expected);
        for block in positions {
            assert_eq!(volume.read_blocks(&owner, block, 1).unwrap(), [2; BLOCK]);
        }
        assert_eq!(volume.read_blocks(&owner, 2 * blocks, 1).unwrap(), [0; BLOCK]);
    }

    #[test]
    fn prepared_committed_four_level_map_caps_capture_at_nine_nodes() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let radix = 256 * VOLUME_CHUNK_SIZE as u64;
        let boundary = radix * 256 * 256;
        owner.create_volume(
            "vol", DatasetId::from_bytes([6; 16]), 2 * boundary + BLOCK as u64, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.geometry.map_level(), 3);
        let blocks = boundary / BLOCK as u64;
        let next_leaf = u64::from(BLOCKS);
        let positions = [0, next_leaf, blocks - 1, blocks];
        for block in positions.into_iter().chain([2 * blocks]) {
            volume.write_blocks(&owner, block, &[1; BLOCK]).unwrap();
        }
        volume.flush(&mut owner).unwrap();
        for block in positions {
            volume.write_blocks(&owner, block, &[2; BLOCK]).unwrap();
        }
        let mut guarded = Vec::new();
        let generation = next_generation(volume.root.generation).unwrap();
        let expected = volume.prepare_volume_write(&owner, generation, &mut guarded).unwrap();
        let captured = volume.capture_local_flush_map(&owner).unwrap();
        assert_eq!(1 + captured.children.len(), 9);
        let prepared = captured.prepare().unwrap();
        assert_eq!(prepared.prepared.objects, guarded);
        prepared.flush(&mut owner).unwrap();

        let owner = reopen(owner);
        let mut volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.map_root, expected);
        for block in positions {
            assert_eq!(volume.read_blocks(&owner, block, 1).unwrap(), [2; BLOCK]);
        }
        assert_eq!(volume.read_blocks(&owner, 2 * blocks, 1).unwrap(), [1; BLOCK]);
        for block in [0, radix / BLOCK as u64, blocks - 1, blocks] {
            volume.write_blocks(&owner, block, &[3; BLOCK]).unwrap();
        }
        assert!(volume.can_prepare_local_flush());
        assert!(!volume.can_capture_local_flush_map());
        assert!(matches!(volume.prepare_local_flush().unwrap().prepared.successor,
            PreparedVolumeSuccessor::Leaves(edits) if edits.len() == 4));
    }

    #[test]
    fn prepared_committed_three_level_map_caps_capture_at_nine_nodes() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let stride = 256 * 256 * VOLUME_CHUNK_SIZE as u64;
        owner.create_volume(
            "vol", DatasetId::from_bytes([6; 16]), 5 * stride, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.geometry.map_level(), 2);
        let blocks = stride / BLOCK as u64;
        for branch in 0..5 {
            volume.write_blocks(&owner, branch * blocks, &[1; BLOCK]).unwrap();
        }
        volume.flush(&mut owner).unwrap();

        for branch in 0..4 {
            volume.write_blocks(&owner, branch * blocks, &[2; BLOCK]).unwrap();
        }
        // A fifth leaf shares both ancestor prefixes with the first leaf.
        let next_leaf = u64::from(BLOCKS);
        volume.write_blocks(&owner, next_leaf, &[4; BLOCK]).unwrap();
        let mut guarded = Vec::new();
        let generation = next_generation(volume.root.generation).unwrap();
        let expected = volume.prepare_volume_write(&owner, generation, &mut guarded).unwrap();
        let captured = volume.capture_local_flush_map(&owner).unwrap();
        assert_eq!(1 + captured.children.len(), 9);
        let prepared = captured.prepare().unwrap();
        assert_eq!(prepared.prepared.objects, guarded);
        prepared.flush(&mut owner).unwrap();

        let owner = reopen(owner);
        let mut volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.map_root, expected);
        assert_eq!(volume.read_blocks(&owner, next_leaf, 1).unwrap(), [4; BLOCK]);
        for branch in 0..5 {
            let byte = if branch < 4 { 2 } else { 1 };
            assert_eq!(volume.read_blocks(&owner, branch * blocks, 1).unwrap(), [byte; BLOCK]);
            volume.write_blocks(&owner, branch * blocks, &[3; BLOCK]).unwrap();
        }
        assert!(volume.can_prepare_local_flush());
        assert!(!volume.can_capture_local_flush_map());
        assert!(matches!(volume.prepare_local_flush().unwrap().prepared.successor,
            PreparedVolumeSuccessor::Leaves(edits) if edits.len() == 5));
    }

    #[test]
    fn prepared_committed_two_level_map_captures_only_touched_children() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([6; 16]);
        let boundary = 256 * VOLUME_CHUNK_SIZE as u64;
        owner.create_volume(
            "vol", id, 3 * boundary + 2 * BLOCK as u64, Vec::new(), DatasetFlags::NONE,
            SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        let stride = boundary / BLOCK as u64;
        for (start, byte) in [(0, 1), (stride, 2), (2 * stride, 3)] {
            volume.write_blocks(&owner, start, &[byte; BLOCK]).unwrap();
        }
        volume.flush(&mut owner).unwrap();
        let before = load_volume_map_node(&owner.pool, volume.root.map_root.unwrap(), 1).unwrap();
        volume.zero_blocks(&owner, 0, 1).unwrap();
        volume.write_blocks(&owner, stride, &[4; BLOCK]).unwrap();
        let next_leaf = stride + u64::from(BLOCKS);
        volume.write_blocks(&owner, next_leaf, &[5; BLOCK]).unwrap();
        volume.write_blocks(&owner, 3 * stride, &[6; BLOCK]).unwrap();
        let mut guarded = Vec::new();
        let generation = next_generation(volume.root.generation).unwrap();
        let expected = volume.prepare_volume_write(&owner, generation, &mut guarded).unwrap();

        let captured = volume.capture_local_flush_map(&owner).unwrap();
        assert_eq!(captured.children.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            [before.children[&0], before.children[&1]]);
        let prepared = captured.prepare().unwrap();
        assert!(matches!(&prepared.prepared.successor,
            PreparedVolumeSuccessor::Ready(encoded) if encoded.root.map_root == expected));
        assert_eq!(prepared.prepared.objects, guarded);
        prepared.flush(&mut owner).unwrap();

        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        let after = load_volume_map_node(&owner.pool, volume.root.map_root.unwrap(), 1).unwrap();
        assert!(!after.children.contains_key(&0));
        assert_eq!(after.children[&2], before.children[&2]);
        for (start, bits) in [(0, [0, 0]), (stride, [4, 0]), (next_leaf, [5, 0]),
                              (2 * stride, [3, 0]), (3 * stride, [6, 0])] {
            assert_eq!(volume.read_blocks(&owner, start, 2).unwrap(), bits.map(|byte| [byte; BLOCK]).concat());
        }
    }

    #[test]
    fn prepared_empty_two_level_map_matches_guarded_tree() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([6; 16]);
        let boundary = 256 * VOLUME_CHUNK_SIZE as u64;
        owner.create_volume(
            "vol", id, boundary + 2 * BLOCK as u64, Vec::new(), DatasetFlags::NONE,
            SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume("vol").unwrap();
        let high = boundary / BLOCK as u64;
        volume.write_blocks(&owner, high, &[3; BLOCK]).unwrap();
        volume.write_blocks(&owner, 0, &[2; BLOCK]).unwrap();
        let mut guarded = Vec::new();
        let root = volume.prepare_volume_write(&owner, next_generation(volume.root.generation).unwrap(),
            &mut guarded).unwrap();
        let expected = volume.encode_successor(next_generation(volume.root.generation).unwrap(), root);
        let prepared = volume.prepare_local_flush().unwrap();
        let PreparedVolumeSuccessor::Ready(encoded) = &prepared.prepared.successor else {
            panic!("empty two-level map requires no committed reads");
        };
        assert_eq!(encoded.reference, expected.reference);
        assert_eq!(encoded.bytes, expected.bytes);
        assert_eq!(decode_volume_root(&encoded.bytes).unwrap().map_root, root);
        assert_eq!(prepared.prepared.objects, guarded);
        prepared.flush(&mut owner).unwrap();
        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.root.map_root, root);
        assert_eq!(volume.committed_reference, expected.reference);
        assert_eq!(volume.read_blocks(&owner, 0, 2).unwrap(), [[2; BLOCK], [0; BLOCK]].concat());
        assert_eq!(volume.read_blocks(&owner, high - 1, 3).unwrap(),
            [[0; BLOCK], [3; BLOCK], [0; BLOCK]].concat());
    }

    #[test]
    fn prepared_two_leaves_share_one_edit_budget() {
        use volume_ranges::{BLOCK, BLOCKS, PAYLOAD_BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 5);
        let mut volume = owner.open_volume("vol").unwrap();
        let start = u64::from(BLOCKS) - (PAYLOAD_BLOCKS / 2) as u64;
        let bytes = vec![0x31; BLOCK * PAYLOAD_BLOCKS];
        volume.write_blocks(&owner, start, &bytes).unwrap();
        let prepared = volume.prepare_local_flush().unwrap();
        assert!(matches!(prepared.prepared.successor, PreparedVolumeSuccessor::Ready(_)));
        drop(prepared);
        volume.write_blocks(&owner, start + PAYLOAD_BLOCKS as u64, &[0x33; BLOCK]).unwrap();
        assert!(volume.prepare_local_flush().is_none());
        volume.flush(&mut owner).unwrap();

        volume.write_blocks(&owner, start, &[0x41; BLOCK]).unwrap();
        volume.zero_blocks(&owner, u64::from(BLOCKS), 1).unwrap();
        volume.prepare_local_flush().unwrap().flush(&mut owner).unwrap();
        let owner = reopen(owner);
        let live = owner.open_volume("vol").unwrap();
        for (block, byte) in [(start, 0x41), (start + 1, 0x31), (u64::from(BLOCKS), 0),
                              (u64::from(BLOCKS) + 1, 0x31), (start + PAYLOAD_BLOCKS as u64, 0x33)] {
            assert_eq!(live.read_blocks(&owner, block, 1).unwrap(), [byte; BLOCK]);
        }
    }

    #[test]
    fn prepared_wide_sparse_leaves_keep_the_preparation_limits() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_volume(
            "vol", DatasetId::from_bytes([5; 16]), 12 * 1024 * 1024,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume_export("vol").unwrap();
        let stride = u64::from(BLOCKS);
        for (leaf, count) in [4, 4, 4, 3, 1].into_iter().enumerate() {
            volume.write_blocks(&owner, leaf as u64 * stride, &vec![leaf as u8 + 1; count * BLOCK])
                .unwrap();
        }
        let prepared = volume.prepare_local_flush().unwrap();
        assert!(matches!(prepared.prepared.successor, PreparedVolumeSuccessor::Ready(_)));
        drop(prepared);
        volume.write_blocks(&owner, 4 * stride + 1, &[6; BLOCK]).unwrap();
        assert!(volume.prepare_local_flush().is_none());
        volume.zero_blocks(&owner, 4 * stride + 1, 1).unwrap();
        volume.prepare_local_flush().unwrap().flush(&mut owner).unwrap();

        for leaf in 0..8 {
            volume.write_blocks(&owner, leaf * stride, &[7; BLOCK]).unwrap();
        }
        assert!(matches!(volume.prepare_local_flush().unwrap().prepared.successor,
            PreparedVolumeSuccessor::Leaves(edits) if edits.len() == 8));
        volume.write_blocks(&owner, 8 * stride, &[7; BLOCK]).unwrap();
        assert!(volume.prepare_local_flush().is_none());
    }

    #[test]
    fn prepared_wide_leaves_bound_base_span_work() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_volume(
            "vol", DatasetId::from_bytes([5; 16]), 8 * 1024 * 1024,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let mut volume = owner.open_volume_export("vol").unwrap();
        for i in 0..64 {
            volume.write_blocks(&owner, 16 + 2 * i, &[1; BLOCK]).unwrap();
        }
        volume.flush(&mut owner).unwrap();
        let stride = u64::from(BLOCKS);
        for leaf in 0..8 {
            volume.write_blocks(&owner, leaf * stride, &[2; BLOCK]).unwrap();
        }
        assert_eq!(volume.dirty_ranges[&0].base.len(), 64);
        assert!(volume.can_prepare_local_flush());
        volume.prepare_local_flush().unwrap().flush(&mut owner).unwrap();

        for leaf in 0..8 {
            volume.write_blocks(&owner, leaf * stride, &[3; BLOCK]).unwrap();
        }
        assert_eq!(volume.dirty_ranges[&0].base.len(), 65);
        assert!(volume.prepare_local_flush().is_none());
    }

    #[test]
    fn busy_writeback_observation_is_local_to_each_export() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "left", 5);
        create_volume(&mut owner, "right", 6);
        let mut left = owner.open_volume_export("left").unwrap();
        let mut right = owner.open_volume_export("right").unwrap();
        left.write_blocks(&owner, 0, &[1; 4096]).unwrap();
        right.write_blocks(&owner, 0, &[2; 4096]).unwrap();
        let held = owner.pending_payload.total();
        owner.request_mounted_volume_writeback(); // No pressure on this singleton.
        assert!(!left.take_mounted_writeback_turn(false));

        // Simulate a stale notification. The turn itself grants no capacity.
        owner.active_volume_exports.writeback_generation.store(owner.generation(), Ordering::Relaxed);
        for volume in [&mut left, &mut right] {
            assert!(volume.take_mounted_writeback_turn(false));
            assert!(!volume.take_mounted_writeback_turn(false));
            assert!(volume.take_mounted_writeback_turn(true));
        }
        assert!(!owner.mounted_volume_writeback_due());
        assert_eq!(owner.pending_payload.total(), held);
    }

    #[test]
    fn guarded_idle_writeback_keeps_the_smaller_preparation_limit() {
        use volume_ranges::{BLOCK, PAYLOAD_BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 5);
        let mut volume = owner.open_volume_export("vol").unwrap();
        assert!(!volume.take_mounted_writeback_turn(true));
        let pack = vec![1; PAYLOAD_BLOCKS * BLOCK];
        volume.write_blocks(&owner, 0, &pack).unwrap();
        assert!(volume.can_prepare_local_flush());
        assert!(volume.take_mounted_writeback_turn(true));
        volume.write_blocks(&owner, PAYLOAD_BLOCKS as u64, &pack).unwrap();
        assert!(!volume.can_prepare_local_flush());
        assert!(volume.take_mounted_writeback_turn(true));

        // A shared barrier cannot fit four packs plus their roots, but
        // the bounded guarded publication can still take the turn.
        volume.write_blocks(&owner, 2 * PAYLOAD_BLOCKS as u64, &pack.repeat(2)).unwrap();
        assert!(!volume.can_prepare_local_flush());
        assert!(volume.take_mounted_writeback_turn(true));
        assert_eq!(owner.pending_payload.total(), volume.claim.reserved_bytes());
        volume.flush(&mut owner).unwrap();
        assert!(!volume.take_mounted_writeback_turn(true));
        assert_eq!(owner.pending_payload.total(), 0);
        assert_eq!(volume.read_blocks(&owner, 0, 4 * PAYLOAD_BLOCKS as u64).unwrap(), pack.repeat(4));
    }

    #[test]
    fn guarded_idle_writeback_limits_payload_and_per_leaf_rounding() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 5);
        let mut volume = owner.open_volume_export("vol").unwrap();
        let chunk = usize::from(BLOCKS);
        volume.write_blocks(&owner, 0, &vec![7; chunk * BLOCK]).unwrap();
        assert!(volume.take_mounted_writeback_turn(true));
        volume.write_blocks(&owner, chunk as u64, &[8; BLOCK]).unwrap();
        assert!(!volume.take_mounted_writeback_turn(true));
        let held = volume.claim.reserved_bytes();
        assert_eq!(owner.pending_payload.total(), held);
        assert_eq!(volume.read_blocks(&owner, chunk as u64 - 1, 2).unwrap(), [[7; BLOCK], [8; BLOCK]].concat());
        drop(volume);

        // Four leaves: 15 + 1 + 1 + 1 payloads, four leaves and ten
        // reserved nodes fit exactly. One more edit needs a new object.
        let mut volume = owner.open_volume_export("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![3; 240 * BLOCK]).unwrap();
        for leaf in 1..=3 {
            volume.write_blocks(&owner, leaf * chunk as u64, &[9; BLOCK]).unwrap();
        }
        assert!(volume.take_mounted_writeback_turn(true));
        volume.write_blocks(&owner, 240, &[1; BLOCK]).unwrap();
        assert!(!volume.take_mounted_writeback_turn(true));
        assert_eq!(owner.pending_payload.total(), volume.claim.reserved_bytes());
    }

    #[test]
    fn mounted_prefix_replans_a_cancelled_page_after_selecting_the_dirty_image() {
        use volume_ranges::{BLOCK, BLOCKS};
        let dir = tempfile::tempdir().unwrap();
        let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
        for image in &images {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap().set_len(64 << 20).unwrap();
        }
        let mut owner = PoolRuntime::open_block_devices(
            dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 }, &StoreOptions::default(),
        ).unwrap();
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"previous",
        ).unwrap();
        create_volume(&mut owner, "vol", 31);
        let mut volume = owner.open_volume_export("vol").unwrap();
        let start = u64::from(BLOCKS) - 1;
        let first = vec![3; usize::from(BLOCKS) * BLOCK];
        volume.write_blocks(&owner, 0, &first).unwrap();
        let mut body = [5; 3 * BLOCK];
        body[..BLOCK].fill(0);
        let write = ClassifiedVolumeWrite::classify_bounded_local(&body);
        // No grant yet: never force an idle drain, but do not buffer
        // a crossing request that could strand a subsequent reservation.
        assert!(!owner.mounted_volume_writeback_due());
        assert!(volume.plan_local_write(start, write).mounted_prefix_for_writeback(&owner).is_some());
        let overlap = ClassifiedVolumeWrite::classify_bounded_local(&first);
        assert!(volume.plan_local_write(0, overlap).mounted_prefix_for_writeback(&owner).is_none());
        owner.root.file_reservations.set(ROOT_DATASET_ID, 4096).unwrap();
        assert!(volume.plan_bounded_local_zero(start, 1, false).mounted_prefix_for_writeback(&owner).is_none());
        let generation = owner.generation();
        let held = owner.pending_payload.total();
        let mut edit = volume.plan_local_write(start, write);
        // A refused drain must not apply any of the crossing request.
        owner.root.file_reservations.set(ROOT_DATASET_ID, 64 << 20).unwrap();
        let prefix = edit.mounted_prefix_for_writeback(&owner).unwrap();
        assert!(matches!(prefix.flush(&mut owner), Err(PoolRuntimeError::Store(StoreError::NoSpace))));
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.pending_payload.total(), held);
        assert_eq!(volume.read_blocks(&owner, start, 3).unwrap(), [[3; BLOCK], [0; BLOCK], [0; BLOCK]].concat());

        owner.root.file_reservations.set(ROOT_DATASET_ID, 4096).unwrap();
        let mut edit = volume.plan_local_write(start, write);
        let prefix = edit.mounted_prefix_for_writeback(&owner).unwrap();
        prefix.flush(&mut owner).unwrap();
        assert_eq!(owner.generation(), generation + 1);
        assert_eq!(owner.pending_payload.total(), 0);
        assert!(edit.can_capture_fresh_leaves());
        let mut edit = edit.capture_fresh_leaves(&owner).unwrap().prepare().unwrap();
        edit.stage_under_owner(&owner).unwrap();
        assert_eq!(volume.read_blocks(&owner, start, 3).unwrap(), body);
        volume.flush(&mut owner).unwrap();
        drop(volume);
        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.read_blocks(&owner, start - 1, 1).unwrap(), [3; BLOCK]);
        assert_eq!(volume.read_blocks(&owner, start, 3).unwrap(), body);
    }

    #[test]
    fn guarded_idle_writeback_keeps_mirror_grant_and_sibling_claim() {
        let dir = tempfile::tempdir().unwrap();
        let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
        for image in &images {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap().set_len(64 << 20).unwrap();
        }
        let mut owner = PoolRuntime::open_block_devices(
            dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 }, &StoreOptions::default(),
        ).unwrap();
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"previous",
        ).unwrap();
        create_volume(&mut owner, "left", 31);
        create_volume(&mut owner, "right", 32);
        owner.root.file_reservations.set(ROOT_DATASET_ID, 4096).unwrap();
        let mut left = owner.open_volume_export("left").unwrap();
        let mut right = owner.open_volume_export("right").unwrap();
        let body = vec![3; 256 << 10];
        left.write_blocks(&owner, 0, &body).unwrap();
        right.write_blocks(&owner, 0, &[4; 4096]).unwrap();
        let held = owner.pending_payload.total();
        let prior = owner.pool().raw_member_next_records();
        let generation = owner.generation();
        assert!(left.take_mounted_writeback_turn(true));
        // Force a refusal that only the protected publication sees.
        owner.root.file_reservations.set(ROOT_DATASET_ID, 64 << 20).unwrap();
        assert!(matches!(left.flush(&mut owner), Err(PoolRuntimeError::Store(StoreError::NoSpace))));
        assert_eq!(owner.pool().raw_member_next_records(), prior);
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.pending_payload.total(), held);
        assert!(!owner.publication_requires_reopen());
        assert_eq!(left.read_blocks(&owner, 0, 64).unwrap(), body);
        owner.root.file_reservations.set(ROOT_DATASET_ID, 4096).unwrap();
        left.flush(&mut owner).unwrap();
        assert_eq!(owner.pending_payload.total(), right.claim.reserved_bytes());
        right.flush(&mut owner).unwrap();
        drop((left, right));
        let owner = reopen(owner);
        assert_eq!(owner.filesystem_reserved_bytes(ROOT_DATASET_ID), 4096);
        assert_eq!(owner.open_volume("left").unwrap().read_blocks(&owner, 0, 64).unwrap(), body);
        assert_eq!(owner.open_volume("right").unwrap().read_blocks(&owner, 0, 1).unwrap(), [4; 4096]);
    }

    #[test]
    fn prepared_flush_bounds_total_edits_and_payloads_separately() {
        use volume_ranges::BLOCK;
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 5);
        let mut volume = owner.open_volume_export("vol").unwrap();
        volume.write_blocks(&owner, 0, &vec![1; 67 * BLOCK]).unwrap();
        volume.flush(&mut owner).unwrap();
        volume.zero_blocks(&owner, 1, 65).unwrap();
        assert!(volume.prepare_local_flush().is_none());
        volume.write_blocks(&owner, 65, &[2; BLOCK]).unwrap();
        assert!(volume.prepare_local_flush().is_none());
        volume.flush(&mut owner).unwrap();

        volume.write_blocks(&owner, 1, &vec![1; 64 * BLOCK]).unwrap();
        volume.flush(&mut owner).unwrap();
        volume.zero_blocks(&owner, 1, 64).unwrap();
        volume.write_blocks(&owner, 1, &vec![3; 17 * BLOCK]).unwrap();
        assert!(volume.prepare_local_flush().is_none());
        volume.zero_blocks(&owner, 17, 1).unwrap();
        volume.prepare_local_flush().unwrap().flush(&mut owner).unwrap();
        drop(volume);
        let owner = reopen(owner);
        let live = owner.open_volume("vol").unwrap();
        let mut expected = vec![0; 67 * BLOCK];
        expected[..BLOCK].fill(1);
        expected[BLOCK..17 * BLOCK].fill(3);
        expected[65 * BLOCK..66 * BLOCK].fill(2);
        expected[66 * BLOCK..].fill(1);
        assert_eq!(live.read_blocks(&owner, 0, 67).unwrap(), expected);
    }

    #[test]
    fn stale_same_volume_handle_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 5);
        let mut first = owner.open_volume("vol").unwrap();
        let mut stale = owner.open_volume("vol").unwrap();
        first.write_blocks(&owner, 0, &vec![1; 4096]).unwrap();
        first.flush(&mut owner).unwrap();
        stale.write_blocks(&owner, 1, &vec![2; 4096]).unwrap();
        assert!(matches!(
            stale.flush(&mut owner),
            Err(PoolRuntimeError::StaleVolumeHandle(stale_id)) if stale_id == id
        ));
        let before = owner.dataset_root(id).unwrap();
        let capacity = owner.physical_capacity().unwrap();
        let prepared = stale.prepare_local_flush().unwrap();
        assert!(matches!(prepared.prepared.successor, PreparedVolumeSuccessor::Ready(_)));
        assert!(matches!(
            prepared.flush(&mut owner),
            Err(PoolRuntimeError::StaleVolumeHandle(stale_id)) if stale_id == id
        ));
        assert_eq!(owner.dataset_root(id).unwrap(), before);
        assert_eq!(owner.physical_capacity().unwrap(), capacity);
        assert_eq!(stale.read_blocks(&owner, 1, 1).unwrap(), [2; 4096]);
    }

    #[test]
    fn volume_snapshot_rollback_can_finish_inside_payload_reserve() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        create_volume(&mut owner, "vol", 5);
        let captured = [0x34; 4096];
        let later = [0x21; 4096];
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &captured).unwrap();
        volume.flush(&mut owner).unwrap();
        owner.create_volume_snapshot("vol@saved").unwrap();
        // Snapshot creation also advances the source's semantic root.
        let mut volume = owner.open_volume("vol").unwrap();
        volume.write_blocks(&owner, 0, &later).unwrap();
        volume.flush(&mut owner).unwrap();

        use_up_raw_payload_credit(&mut owner);
        let mut owner = reopen(owner);
        let mut before = owner.open_volume("vol").unwrap();
        assert_eq!(before.read_blocks(&owner, 0, 1).unwrap(), later);
        assert!(matches!(
            before.write_blocks(&owner, 1, &later),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })
        ));
        let saved = owner.list_volume_snapshots().unwrap();
        owner.restore_volume_snapshot("vol@saved").unwrap();
        assert_eq!(before.read_blocks(&owner, 0, 1).unwrap(), later);
        let owner = reopen(owner);
        assert_eq!(owner.list_volume_snapshots().unwrap(), saved);
        assert_eq!(
            owner.open_volume("vol").unwrap().read_blocks(&owner, 0, 1).unwrap(),
            captured,
        );
    }

    #[test]
    fn catalog_growth_funds_each_pending_publication_before_rename() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let spare = create_volume(&mut owner, "spare", 11);
        create_volume(&mut owner, "left", 12);
        create_volume(&mut owner, "right", 13);
        let mut left = owner.open_volume_export("left").unwrap();
        let mut right = owner.open_volume_export("right").unwrap();
        left.write_blocks(&owner, 0, &[1; 4096]).unwrap();
        right.write_blocks(&owner, 1, &[2; 4096]).unwrap();
        let one = left.claim.reserved_bytes();
        let held = owner.pending_payload.total();
        assert_eq!(held, 2 * one);
        let before = owner.pool().raw_member_next_records();
        let long = "a-longer-name-for-the-detached-volume";
        let mut candidate = owner.root.clone();
        candidate.catalog.edit().rename("spare", long).unwrap();
        candidate.member_next_records = before.clone();
        let len = encode_pool_root(&candidate).len() as u64;
        let growth = len - owner.canonical_root_len;
        assert!(growth > 0);
        let floor = owner.pool().pool_stats().available_bytes - len - held - 2 * growth;
        owner.pool_mut().set_low_watermark_bytes(floor + 1);
        let result = owner.rename_dataset("spare", long);
        assert!(matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))), "{result:?}");
        assert_eq!(owner.pool().raw_member_next_records(), before);
        assert_eq!(owner.pending_payload.total(), held);
        assert_eq!(owner.dataset_catalog().lookup("spare").unwrap(), spare);
        assert!(!owner.publication_requires_reopen());
        owner.pool_mut().set_low_watermark_bytes(floor);
        assert_eq!(owner.rename_dataset("spare", long).unwrap(), spare);
        assert_eq!(owner.pending_payload.total(), held + 2 * growth);
        right.flush(&mut owner).unwrap();
        assert_eq!(owner.pending_payload.total(), one + growth);
        left.flush(&mut owner).unwrap();
        assert_eq!(owner.pending_payload.total(), 0);
        drop((left, right));
        let owner = reopen(owner);
        assert_eq!(owner.dataset_catalog().lookup(long).unwrap(), spare);
        for (path, block, value) in [("left", 0, 1), ("right", 1, 2)] {
            let volume = owner.open_volume(path).unwrap();
            assert_eq!(volume.read_blocks(&owner, block, 1).unwrap(), [value; 4096]);
        }
    }

    #[test]
    fn raw_catalog_rename_refuses_without_spending_an_admitted_write() {
        let singleton = tempfile::tempdir().unwrap();
        let mirror = tempfile::tempdir().unwrap();
        let images = [mirror.path().join("member-a.img"), mirror.path().join("member-b.img")];
        for (image, size) in images.iter().zip([16, 20]) {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                .set_len(size << 20).unwrap();
        }
        let replicated = PoolRuntime::open_block_devices(
            mirror.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        ).unwrap();
        assert!(replicated.pool().has_complete_raw_protection_mirror());
        for (mut owner, copies) in [(runtime(singleton.path()), 1), (replicated, 2)] {
            let spare = create_volume(&mut owner, "spare", 11);
            create_volume(&mut owner, "held", 12);
            let mut held = owner.open_volume("held").unwrap();
            held.write_blocks(&owner, 0, &[0x52; 4096]).unwrap();
            let claim = held.claim.reserved_bytes();
            assert!(claim > 0);
            let free = owner.pool().pool_stats().available_bytes;
            let births = owner.pool().raw_member_next_records();
            assert_eq!(births.len(), copies);
            owner.pool_mut().set_low_watermark_bytes(free - claim);
            let result = owner.rename_dataset("spare", "renamed");
            assert!(matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))),
                "{copies} copies: {result:?}");
            assert_eq!(owner.pool().raw_member_next_records(), births);
            assert_eq!(owner.dataset_catalog().lookup("spare").unwrap(), spare);
            assert!(owner.dataset_catalog().lookup("renamed").is_err());
            assert!(!owner.publication_requires_reopen());
            assert_eq!(owner.pending_payload.total(), claim);
            owner.pool_mut().set_low_watermark_bytes(0);
            held.flush(&mut owner).unwrap();
            drop(held);
            assert_eq!(owner.rename_dataset("spare", "renamed").unwrap(), spare);

            let owner = reopen(owner);
            assert_eq!(owner.dataset_catalog().lookup("renamed").unwrap(), spare);
            assert_eq!(owner.open_volume("held").unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x52; 4096]);
        }
    }

    #[test]
    fn raw_filesystem_destroy_preserves_an_admitted_sibling_write() {
        let singleton = tempfile::tempdir().unwrap();
        let mirror = tempfile::tempdir().unwrap();
        let images = [mirror.path().join("member-a.img"), mirror.path().join("member-b.img")];
        for (image, size) in images.iter().zip([16, 20]) {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                .set_len(size << 20).unwrap();
        }
        let replicated = PoolRuntime::open_block_devices(
            mirror.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        ).unwrap();
        assert!(replicated.pool().has_complete_raw_protection_mirror());
        for mut owner in [runtime(singleton.path()), replicated] {
            let id = DatasetId::from_bytes([11; 16]);
            owner.create_dataset_with_root(
                "spare", id, DatasetType::Filesystem, Vec::new(), DatasetFlags::NONE,
                SyncGuarantee::Local, 1, b"spare root",
            ).unwrap();
            create_volume(&mut owner, "held", 12);
            let selected = owner.dataset_root(id).unwrap();
            let mut held = owner.open_volume("held").unwrap();
            let payload = [0x52; 4096];
            held.write_blocks(&owner, 0, &payload).unwrap();
            let claim = held.claim.reserved_bytes();
            assert!(claim > 0);
            let free = owner.pool().pool_stats().available_bytes;
            let births = owner.pool().raw_member_next_records();
            let generation = owner.generation();
            owner.pool_mut().set_low_watermark_bytes(free - claim);
            let result = owner.destroy_filesystem("spare");
            assert!(matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))),
                "{} copies: {result:?}", births.len());
            assert_eq!(owner.pool().raw_member_next_records(), births);
            assert_eq!(owner.generation(), generation);
            assert_eq!(owner.dataset_catalog().lookup("spare").unwrap(), id);
            assert_eq!(owner.dataset_root(id), Some(selected));
            assert!(!owner.publication_requires_reopen());
            assert_eq!(owner.pending_payload.total(), claim);

            owner.pool_mut().set_low_watermark_bytes(0);
            held.flush(&mut owner).unwrap();
            drop(held);
            let mut owner = reopen(owner);
            assert_eq!(owner.dataset_catalog().lookup("spare").unwrap(), id);
            assert_eq!(owner.dataset_root(id), Some(selected));
            assert_eq!(owner.load_dataset_root(id, DatasetRootKind::Filesystem).unwrap(), b"spare root");
            assert_eq!(owner.open_volume("held").unwrap().read_blocks(&owner, 0, 1).unwrap(), payload);
            assert_eq!(owner.destroy_filesystem("spare").unwrap(), id);
            let owner = reopen(owner);
            assert!(owner.dataset_catalog().lookup("spare").is_err());
            assert!(owner.dataset_root(id).is_none());
            assert_eq!(owner.open_volume("held").unwrap().read_blocks(&owner, 0, 1).unwrap(), payload);
        }
    }

    #[test]
    fn raw_volume_release_preserves_held_sibling_and_defers_handoff() {
        let singleton = tempfile::tempdir().unwrap();
        let mirror = tempfile::tempdir().unwrap();
        let images = [mirror.path().join("member-a.img"), mirror.path().join("member-b.img")];
        for (image, size) in images.iter().zip([16, 20]) {
            OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                .set_len(size << 20).unwrap();
        }
        let replicated = PoolRuntime::open_block_devices(
            mirror.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
            &StoreOptions::default(),
        ).unwrap();
        assert!(replicated.pool().has_complete_raw_protection_mirror());
        let mut defects = Vec::new();
        for mut owner in [runtime(singleton.path()), replicated] {
            let released = create_volume(&mut owner, "released", 11);
            let source = create_volume(&mut owner, "source", 12);
            let sibling = create_volume(&mut owner, "held", 13);
            for (name, value) in [("released", 0x31), ("source", 0x53)] {
                let mut volume = owner.open_volume(name).unwrap();
                volume.write_blocks(&owner, 0, &[value; 4096]).unwrap();
                volume.flush(&mut owner).unwrap();
            }
            let snapshot = owner.create_volume_snapshot("source@kept").unwrap();
            let clone = owner.create_volume_clone("clone", "source@kept").unwrap();
            let other = owner.create_volume_snapshot("source@other").unwrap();
            let mut held = owner.open_volume("held").unwrap();
            let payload = [0x52; 4096];
            held.write_blocks(&owner, 0, &payload).unwrap();
            let claim = held.claim.reserved_bytes();
            assert!(claim > 0);
            let release = |owner: &mut PoolRuntime, name| match name {
                "released" => owner.destroy_volume(name).map(|result| result.reclaim),
                "clone" => owner.destroy_volume_clone(name).map(|result| result.reclaim),
                _ => owner.destroy_volume_snapshot(name).map(|result| result.reclaim),
            };
            // Use an independent snapshot here: the retained clone must
            // block removal of its own origin regardless of append space.
            // Capture a detached expectation. Keeping a publication candidate
            // alive would intentionally prohibit the real selector below.
            let before = owner.generation();
            let before_len = encode_pool_root(&owner.root).len();
            let before_rows: Vec<_> = owner.root.dataset_roots.iter().collect();
            let free = owner.pool().pool_stats().available_bytes;
            let births = owner.pool().raw_member_next_records();
            owner.pool_mut().set_low_watermark_bytes(free - claim);
            for name in ["released", "clone", "source@other"] {
                let result = release(&mut owner, name);
                let after = owner.pool().raw_member_next_records();
                if !matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))) || after != births {
                    defects.push(format!("{} copies, {name}: {result:?}; before={births:?}, after={after:?}", births.len()));
                    break;
                }
                assert_eq!(owner.generation(), before);
                assert!(owner.root.dataset_roots.iter().eq(before_rows.iter().copied()));
                assert!(owner.dataset_catalog().lookup(name).is_ok());
                assert!(!owner.publication_requires_reopen());
                assert_eq!(owner.pending_payload.total(), claim);
            }
            if defects.iter().any(|defect| defect.starts_with(&format!("{} copies", births.len()))) {
                continue;
            }
            owner.pool_mut().set_low_watermark_bytes(0);
            for name in ["released", "clone", "source@other"] {
                let outcome = release(&mut owner, name).unwrap();
                assert!(outcome.candidate_objects > 0 && outcome.pending_objects > 0);
                assert_eq!(outcome.handed_off_objects, 0);
                assert!(outcome.handoff_error.is_none());
                assert!(owner.dataset_catalog().lookup(name).is_err());
                // Only a selected shorter encoding can return credit. The
                // held map, volume root and payload retain their full price.
                let saved = before_len - encode_pool_root(&owner.root).len();
                assert!(saved > 0);
                assert_eq!(held.claim.reserved_bytes(), claim - saved as u64);
                assert_eq!(owner.pending_payload.total(), held.claim.reserved_bytes());
            }
            held.flush(&mut owner).unwrap();
            drop(held);
            let owner = reopen(owner);
            assert_eq!(owner.pending_volume_reclaim_objects(), 0);
            assert!(!owner.publication_requires_reopen());
            for id in [released, clone.clone_id, other.snapshot_id] {
                assert!(owner.dataset_root(id).is_none());
            }
            assert!(owner.dataset_root(source).is_some());
            assert!(owner.dataset_root(sibling).is_some());
            assert_eq!(owner.list_volume_snapshots().unwrap(), vec![snapshot]);
            assert_eq!(owner.open_volume("source").unwrap().read_blocks(&owner, 0, 1).unwrap(), [0x53; 4096]);
            assert_eq!(owner.open_volume("held").unwrap().read_blocks(&owner, 0, 1).unwrap(), payload);
        }
        assert!(defects.is_empty(), "{}", defects.join("\n"));
    }

    #[test]
    fn raw_volume_snapshot_refuses_without_spending_an_admitted_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "source", 11);
        create_volume(&mut owner, "held", 12);
        let mut source = owner.open_volume("source").unwrap();
        source.write_blocks(&owner, 0, &[0x31; 4096]).unwrap();
        source.flush(&mut owner).unwrap();
        let kept = owner.create_volume_snapshot("source@kept").unwrap();
        let selected = owner.dataset_root(id).unwrap();
        let mut held = owner.open_volume("held").unwrap();
        held.write_blocks(&owner, 0, &[0x52; 4096]).unwrap();
        let claim = held.claim.reserved_bytes();
        let free = owner.pool().pool_stats().available_bytes;
        let births = owner.pool().raw_member_next_records();
        owner.pool_mut().set_low_watermark_bytes(free - claim);
        let result = owner.create_volume_snapshot("source@refused");
        assert!(
            matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))),
            "{result:?}"
        );
        assert_eq!(owner.pool().raw_member_next_records(), births);
        assert_eq!(owner.dataset_root(id).unwrap(), selected);
        assert_eq!(owner.list_volume_snapshots().unwrap(), vec![kept.clone()]);
        assert!(!owner.publication_requires_reopen());
        assert_eq!(owner.pending_payload.total(), claim);
        // The rejected admin operation cannot consume this reservation.
        owner.pool_mut().set_low_watermark_bytes(0);
        held.flush(&mut owner).unwrap();

        let mut owner = reopen(owner);
        assert_eq!(owner.list_volume_snapshots().unwrap(), vec![kept]);
        assert_eq!(owner.dataset_root(id).unwrap(), selected);
        for (name, expected) in [("source", 0x31), ("held", 0x52)] {
            assert_eq!(
                owner.open_volume(name).unwrap().read_blocks(&owner, 0, 1).unwrap(),
                [expected; 4096]
            );
        }
        assert_eq!(
            owner.create_volume_snapshot("source@next").unwrap().snapshot_generation,
            2
        );
    }

    #[test]
    fn raw_volume_provisioning_refuses_without_spending_an_admitted_write() {
        for clone in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut owner = runtime(dir.path());
            create_volume(&mut owner, "source", 11);
            create_volume(&mut owner, "held", 12);
            let mut source = owner.open_volume("source").unwrap();
            source.write_blocks(&owner, 0, &[0x31; 4096]).unwrap();
            source.flush(&mut owner).unwrap();
            let kept = owner.create_volume_snapshot("source@kept").unwrap();
            let mut held = owner.open_volume("held").unwrap();
            held.write_blocks(&owner, 0, &[0x52; 4096]).unwrap();
            let claim = held.claim.reserved_bytes();
            let free = owner.pool().pool_stats().available_bytes;
            let births = owner.pool().raw_member_next_records();
            owner.pool_mut().set_low_watermark_bytes(free - claim);
            let result = if clone {
                owner.create_volume_clone("refused", "source@kept").map(|_| ())
            } else {
                owner
                    .create_volume(
                        "refused",
                        DatasetId::from_bytes([13; 16]),
                        4 * 1024 * 1024,
                        Vec::new(),
                        DatasetFlags::NONE,
                        SyncGuarantee::Local,
                    )
                    .map(|_| ())
            };
            assert!(
                matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))),
                "clone={clone}: {result:?}"
            );
            assert_eq!(
                owner.pool().raw_member_next_records(),
                births,
                "clone={clone}"
            );
            assert!(!owner.dataset_catalog().contains("refused"));
            assert!(!owner.publication_requires_reopen());
            assert_eq!(owner.pending_payload.total(), claim);
            owner.pool_mut().set_low_watermark_bytes(0);
            held.flush(&mut owner).unwrap();

            let owner = reopen(owner);
            assert!(!owner.dataset_catalog().contains("refused"));
            assert_eq!(owner.list_volume_snapshots().unwrap(), vec![kept]);
            for (name, expected) in [("source", 0x31), ("held", 0x52)] {
                assert_eq!(
                    owner.open_volume(name).unwrap().read_blocks(&owner, 0, 1).unwrap(),
                    [expected; 4096]
                );
            }
        }
    }

    #[test]
    fn mirrored_named_volume_administration_preserves_admitted_credit() {
        let mut defects = Vec::new();
        for op in ["snapshot", "create", "clone", "resize"] {
            let dir = tempfile::tempdir().unwrap();
            let images = [dir.path().join("member-a.img"), dir.path().join("member-b.img")];
            for (image, size) in images.iter().zip([16, 20]) {
                OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                    .set_len(size << 20).unwrap();
            }
            let mut owner = PoolRuntime::open_block_devices(
                dir.path(), &images, "tank", PoolRedundancyPolicy::Replicated { copies: 2 },
                &StoreOptions::default(),
            ).unwrap();
            assert!(owner.pool().has_complete_raw_protection_mirror());
            let id = create_volume(&mut owner, "source", 11);
            create_volume(&mut owner, "held", 12);
            let mut source = owner.open_volume("source").unwrap();
            source.write_blocks(&owner, 0, &[0x31; 4096]).unwrap();
            source.write_blocks(&owner, 257, &[0x53; 4096]).unwrap();
            source.flush(&mut owner).unwrap();
            let geometry = source.geometry();
            drop(source);
            let kept = owner.create_volume_snapshot("source@kept").unwrap();
            let selected = owner.dataset_root(id).unwrap();
            let generation = owner.generation();
            let mut held = owner.open_volume("held").unwrap();
            held.write_blocks(&owner, 0, &[0x52; 4096]).unwrap();
            let claim = held.claim.reserved_bytes();
            assert!(claim > 0);
            let free = owner.pool().pool_stats().available_bytes;
            let births = owner.pool().raw_member_next_records();
            assert_eq!(births.len(), 2);
            owner.pool_mut().set_low_watermark_bytes(free - claim);
            let result = match op {
                "snapshot" => owner.create_volume_snapshot("source@refused").map(|_| ()),
                "create" => owner.create_volume("refused", DatasetId::from_bytes([13; 16]),
                    4 << 20, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).map(|_| ()),
                "clone" => owner.create_volume_clone("refused", "source@kept").map(|_| ()),
                "resize" => owner.resize_volume("source", 1024 * 1024 + 2 * 4096).map(|_| ()),
                _ => unreachable!(),
            };
            let after = owner.pool().raw_member_next_records();
            if !matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))) || after != births {
                defects.push(format!("{op}: {result:?}; before={births:?}, after={after:?}"));
                continue;
            }
            assert_eq!(owner.generation(), generation, "{op}");
            assert!(!owner.publication_requires_reopen(), "{op}");
            assert_eq!(owner.pending_payload.total(), claim, "{op}");
            owner.pool_mut().set_low_watermark_bytes(0);
            held.flush(&mut owner).unwrap();
            drop(held);
            let owner = reopen(owner);
            assert!(!owner.dataset_catalog().contains("refused"), "{op}");
            assert_eq!(owner.list_volume_snapshots().unwrap(), vec![kept], "{op}");
            assert_eq!(owner.dataset_root(id).unwrap(), selected, "{op}");
            let source = owner.open_volume("source").unwrap();
            assert_eq!(source.geometry(), geometry, "{op}");
            assert_eq!(source.read_blocks(&owner, 0, 1).unwrap(), [0x31; 4096], "{op}");
            assert_eq!(source.read_blocks(&owner, 257, 1).unwrap(), [0x53; 4096], "{op}");
            assert_eq!(owner.open_volume("held").unwrap().read_blocks(&owner, 0, 1).unwrap(),
                [0x52; 4096], "{op}");
        }
        assert!(defects.is_empty(), "{}", defects.join("\n"));
    }

    #[test]
    fn full_raw_volume_resize_refuses_before_map_append() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = create_volume(&mut owner, "vol", 5);
        let mut volume = owner.open_volume("vol").unwrap();
        let tail = VOLUME_CHUNK_SIZE as u64 / 4096;
        let retained = [0x17; 4096];
        let removed = [0x31; 4096];
        volume.write_blocks(&owner, tail, &retained).unwrap();
        volume.write_blocks(&owner, tail + 1, &removed).unwrap();
        volume.write_blocks(&owner, 2 * tail, &removed).unwrap();
        volume.flush(&mut owner).unwrap();
        use_up_raw_payload_credit(&mut owner);
        let mut owner = reopen(owner);
        let selected = owner.dataset_root(id).unwrap();
        let capacity = owner.open_volume("vol").unwrap().geometry();
        let births = owner.pool().raw_member_next_records();
        let next = 2 * VOLUME_CHUNK_SIZE as u64 + 4096;
        assert!(matches!(
            owner.resize_volume("vol", next),
            Err(PoolRuntimeError::Store(StoreError::NoSpace))
        ));
        assert_eq!(owner.pool().raw_member_next_records(), births);
        assert_eq!(owner.dataset_root(id).unwrap(), selected);
        assert!(!owner.publication_requires_reopen());
        owner.pool_mut().sync_all().unwrap();

        let owner = reopen(owner);
        let volume = owner.open_volume("vol").unwrap();
        assert_eq!(volume.geometry(), capacity);
        assert_eq!(volume.read_blocks(&owner, tail, 1).unwrap(), retained);
        assert_eq!(volume.read_blocks(&owner, tail + 1, 1).unwrap(), removed);
        assert_eq!(volume.read_blocks(&owner, 2 * tail, 1).unwrap(), removed);
    }

    fn use_up_raw_payload_credit(owner: &mut PoolRuntime) {
        owner.pool_mut().set_low_watermark_bytes(0);
        let filler = vec![0x5a; 1 << 20];
        let mut n = 0_u64;
        while owner.pool().raw_data_append_credit().unwrap().unwrap() > 0 {
            assert!(n < 64, "the fixture must reach the raw append reserve");
            let key = ObjectKey::from_name(&n.to_le_bytes());
            owner
                .pool_mut()
                .raw_primary_store_mut()
                .put(key, &filler)
                .unwrap();
            owner.pool_mut().sync_all().unwrap();
            n += 1;
        }
        assert_eq!(owner.pool().raw_data_append_credit().unwrap(), Some(0));
    }

    #[test]
    fn combined_filesystem_checkpoint_declines_before_writes_and_keeps_selected_data() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"previous",
        ).unwrap();
        let previous_frontier = owner.pool().raw_member_next_records();
        let generation = owner.generation();
        let update = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: 2,
            bytes: b"next",
            unwritten_bytes: 0,
        };
        let key = ObjectKey::from_name(b"combined filesystem test dependency");
        let oversized = [(key, vec![0x67; 256 * 1024])];
        let encodings = POOL_ROOT_ENCODINGS.get();
        let catalog = owner.root.catalog.clone();
        assert!(!owner
            .try_publish_combined_filesystem_checkpoint(&update, None, &oversized)
            .unwrap());
        assert!(owner.pool_mut().fund_checkpoint(&[], 64, CheckpointBudget::Combined(u64::MAX))
            .unwrap().is_none());
        owner.pool_mut().set_low_watermark_bytes(1);
        assert!(!owner.try_publish_combined_filesystem_checkpoint(&update, None, &[]).unwrap());
        owner.pool_mut().set_low_watermark_bytes(0);
        assert_eq!(owner.pool().raw_member_next_records(), previous_frontier);
        assert_eq!(owner.generation(), generation);
        assert!(!owner.publication_requires_reopen());
        assert!(owner.pool().get(DeviceIoClass::Data, key).unwrap().is_none());
        assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), b"previous");

        let transaction = [(key, b"immutable dependency".to_vec())];
        assert_eq!(POOL_ROOT_ENCODINGS.get(), encodings, "a refused quote must not encode a root");
        assert!(owner.try_publish_combined_filesystem_checkpoint(&update, None, &transaction).unwrap());
        assert_eq!(POOL_ROOT_ENCODINGS.get() - encodings, 1);
        assert!(Arc::ptr_eq(&catalog.join, &owner.root.catalog.join));
        assert!(Arc::ptr_eq(&catalog.wire, &owner.root.catalog.wire));
        let (selected, _) = owner.pool().get_with_current_receipt(
            DeviceIoClass::Data, canonical_pool_root_key(),
        ).unwrap().unwrap();
        assert_eq!(selected.len() as u64, owner.canonical_root_len);
        assert_eq!(selected, encode_pool_root(&owner.root));
        assert_eq!(owner.generation(), generation + 1);

        let frontier = owner.pool().raw_member_next_records();
        let conflict = [(key, b"different bytes".to_vec())];
        let newer = DatasetRootUpdate { semantic_generation: 3, bytes: b"newer", ..update };
        // A fresh raw import advances to the end of the last reserved
        // generation interval. Exercise an admissible collision before
        // reopen, where the intentional no-extension guard cannot decline.
        let conflict_result = owner.try_publish_combined_filesystem_checkpoint(&newer, None, &conflict);
        assert!(matches!(
            conflict_result,
            Err(PoolRuntimeError::Store(StoreError::ImmutableKeyOccupied { key: found })) if found == key
        ), "{conflict_result:?}");
        assert_eq!(owner.pool().raw_member_next_records(), frontier);
        assert_eq!(owner.generation(), generation + 1);

        let owner = reopen(owner);
        assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), b"next");
        assert_eq!(owner.pool().get(DeviceIoClass::Data, key).unwrap().as_deref(), Some(transaction[0].1.as_slice()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn mounted_oversize_decline_transfers_one_candidate_without_any_submission() {
        combined_candidate_barrier_admission(false);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn mounted_busy_barrier_refuses_before_planning_then_posts_once() {
        combined_candidate_barrier_admission(true);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn successor_preview_and_resize_hold_the_same_sibling_floor() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let fence = std::fs::File::create(dir.path().join("claim")).unwrap();
        owner.pool().admit_fixture_host(fence).unwrap();
        let host = owner.pool().join_host_io(Some(1)).unwrap();
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
        ).unwrap();
        let sibling = DatasetId::from_bytes([6; 16]);
        let mut claim = owner.payload_claim();
        let price = owner.canonical_root_append_cost() + 4096;
        claim.replace_filesystem(&owner, ROOT_DATASET_ID, 0, std::iter::empty(), price, true).unwrap();
        let original = owner.payload_cut();
        let update = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID, kind: DatasetRootKind::Filesystem,
            semantic_generation: 2, bytes: b"next", unwritten_bytes: 0,
        };
        let turn = host.transactions().try_checkpoint().unwrap();
        let FilesystemIssue::Posted(mut job) = owner.issue_combined_filesystem_checkpoint(
            FilesystemCut::live(&turn), &update, None, &[], FilesystemFallback::Ordinary,
        ).unwrap() else { panic!("expected a residual-credit selector"); };
        owner.preview_checkpoint_file(ROOT_DATASET_ID, 0, std::iter::empty(), Some(&claim), price).unwrap();
        assert!(matches!(owner.preview_checkpoint_file(ROOT_DATASET_ID, 0,
            [(sibling, 4096)].into_iter(), Some(&claim), price), Err(PoolRuntimeError::FileSuccessorDeferred)));
        assert!(matches!(claim.replace_filesystem(&owner, ROOT_DATASET_ID, 0,
            [(sibling, 4096)].into_iter(), price, true), Err(PoolRuntimeError::FileSuccessorDeferred)));
        assert!(owner.funded_at(&original, &claim));
        assert_eq!(claim.reserved_bytes(), price);
        assert!(!owner.publication_requires_reopen());
        claim.replace_filesystem(&owner, ROOT_DATASET_ID, 0, std::iter::empty(), price, true).unwrap();
        assert!(!owner.funded_at(&original, &claim));
        assert_eq!(claim.reserved_bytes(), price);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !owner.finish_combined_filesystem_checkpoint(&mut job).unwrap() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!owner.publication_requires_reopen());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn projected_named_filesystem_uses_only_its_coupled_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let fence = std::fs::File::create(dir.path().join("claim")).unwrap();
        owner.pool().admit_fixture_host(fence).unwrap();
        let host = owner.pool().join_host_io(Some(1)).unwrap();
        let named = DatasetId::from_bytes([0x45; 16]);
        for (path, id) in [("root", ROOT_DATASET_ID), ("named", named)] {
            owner.create_dataset_with_root(
                path, id, DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, path.as_bytes(),
            ).unwrap();
        }
        let default = owner.dataset_root(ROOT_DATASET_ID).unwrap();
        let predecessor = owner.dataset_root(named).unwrap();
        let update = DatasetRootUpdate {
            dataset_id: named, kind: DatasetRootKind::Filesystem,
            semantic_generation: 2, bytes: b"named successor", unwritten_bytes: 0,
        };
        let key = filesystem_object_key(named, ObjectKey::from_name(b"projected entry"));
        let entries = [(key, b"named dependency".to_vec())];
        let before = owner.pool().raw_member_next_records();
        let held = host.reserve(tidefs_local_object_store::host_io::Lane::Barrier).unwrap().unwrap();
        assert!(host.transactions().try_checkpoint().is_none());
        assert_eq!(owner.pool().raw_member_next_records(), before);
        drop(held);
        let turn = host.transactions().try_checkpoint().unwrap();
        let cut = FilesystemCut::projected(&turn);
        let wrong_queue = FilesystemReclaimQueueUpdate { dataset_id: ROOT_DATASET_ID, index: &[], pages: &[] };
        assert!(matches!(owner.issue_combined_filesystem_checkpoint(
            cut, &update, Some(wrong_queue), &entries, FilesystemFallback::Coupled,
        ).unwrap(), FilesystemIssue::NotApplicable));
        assert_eq!(owner.pool().raw_member_next_records(), before);
        assert_eq!(owner.dataset_root(named), Some(predecessor));
        assert!(owner.pool().get(DeviceIoClass::Data, key).unwrap().is_none());

        let FilesystemIssue::Posted(mut job) = owner.issue_combined_filesystem_checkpoint(
            cut, &update, None, &entries, FilesystemFallback::Coupled,
        ).unwrap() else { panic!("expected a named coupled checkpoint, not a guarded selection"); };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !owner.finish_combined_filesystem_checkpoint(&mut job).unwrap() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let selected_frontier = owner.pool().raw_member_next_records();
        let sync = owner.begin_posted_filesystem_sync(&mut job).unwrap();
        assert!(owner.try_finish_posted_filesystem_sync(sync).unwrap());
        assert_eq!(owner.pool().raw_member_next_records(), selected_frontier);
        assert_eq!(owner.dataset_root(ROOT_DATASET_ID), Some(default));
        assert_ne!(owner.dataset_root(named), Some(predecessor));
        drop(job);
        drop(turn);
        host.retire().unwrap();
        let owner = reopen(owner);
        assert_eq!(owner.dataset_root(ROOT_DATASET_ID), Some(default));
        assert_eq!(owner.load_dataset_root(named, DatasetRootKind::Filesystem).unwrap(), b"named successor");
        assert_eq!(owner.pool().get(DeviceIoClass::Data, key).unwrap().as_deref(), Some(&b"named dependency"[..]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn selected_filesystem_keeps_its_turn_until_typed_confirmation_or_fence() {
        fn join(mut collect: impl FnMut() -> Result<bool>) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !collect().unwrap() {
                assert!(std::time::Instant::now() < deadline, "provider did not return the exact terminal");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        for cancel in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut owner = runtime(dir.path());
            let fence = std::fs::File::create(dir.path().join("claim")).unwrap();
            owner.pool().admit_fixture_host(fence).unwrap();
            let host = owner.pool().join_host_io(Some(1)).unwrap();
            owner.create_dataset_with_root(
                "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
            ).unwrap();
            let key = ObjectKey::from_name(b"committed dependency");
            let entries = [(key, b"signed row".to_vec())];
            let update = DatasetRootUpdate {
                dataset_id: ROOT_DATASET_ID, kind: DatasetRootKind::Filesystem,
                semantic_generation: 2, bytes: b"successor", unwritten_bytes: 0,
            };
            let turn = host.transactions().try_checkpoint().unwrap();
            let FilesystemIssue::Posted(mut job) = owner.issue_combined_filesystem_checkpoint(
                FilesystemCut::live(&turn), &update, None, &entries, FilesystemFallback::Ordinary,
            ).unwrap() else { panic!("expected a posted selection"); };
            join(|| owner.finish_combined_filesystem_checkpoint(&mut job));
            assert!(owner.publisher.idle());
            assert!(host.transactions().try_checkpoint().is_none(), "the caller still owns the turn");
            assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), b"successor");
            if cancel {
                // Lost local confirmation after a valid terminal is not a
                // lost provider reply. It must still fence this import.
                owner.abort_posted_filesystem_checkpoint(&mut job);
                assert!(!host.lost() && owner.publication_requires_reopen());
                assert!(owner.begin_posted_filesystem_sync(&mut job).is_err());
                continue;
            }
            let sync = owner.begin_posted_filesystem_sync(&mut job).unwrap();
            assert!(owner.try_finish_posted_filesystem_sync(sync).unwrap());
            drop(turn);
            host.retire().unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    fn combined_candidate_barrier_admission(saturated: bool) {
        use tidefs_local_object_store::host_io::Lane;
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let fence = std::fs::File::create(dir.path().join("claim")).unwrap();
        owner.pool().admit_fixture_host(fence).unwrap();
        let host = owner.pool().join_host_io(Some(1)).unwrap();
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"previous",
        ).unwrap();
        let key = ObjectKey::from_name(b"named dependency for clean decline");
        let entries = [(key, vec![0x67; if saturated { 4096 } else { 256 * 1024 }])];
        let update = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID, kind: DatasetRootKind::Filesystem,
            semantic_generation: 2, bytes: b"next", unwritten_bytes: 0,
        };
        let generation = owner.generation();
        let frontier = owner.pool().raw_member_next_records();
        let before = ROOT_CANDIDATES.get();
        let prices = FILE_OBLIGATIONS.get();
        let ports = host.activity().collect::<Vec<_>>();
        if saturated {
            // No late bypass. A port with no active member I/O is still
            // unavailable to a second user. No candidate can be built.
            let held = host.reserve(Lane::Barrier).unwrap().unwrap();
            assert!(host.transactions().try_checkpoint().is_none());
            assert_eq!(owner.generation(), generation);
            assert_eq!((ROOT_CANDIDATES.get(), FILE_OBLIGATIONS.get()), (before, prices));
            assert_eq!(owner.pool().raw_member_next_records(), frontier);
            drop(held);
            assert_eq!(host.activity().collect::<Vec<_>>(), ports);
        }
        let turn = host.transactions().try_checkpoint().unwrap();
        assert!(host.reserve(Lane::Barrier).unwrap().is_none());
        let activity = |barrier_held, barrier_completed| ports.iter().map(|&(lane, width, held, completed)| {
            if lane == "barrier" { (lane, width, held + barrier_held, completed + barrier_completed) }
            else { (lane, width, held, completed) }
        }).collect::<Vec<_>>();
        assert_eq!(host.activity().collect::<Vec<_>>(), activity(1, 0));
        let issued = owner.issue_combined_filesystem_checkpoint(FilesystemCut::live(&turn), &update, None,
            &entries, FilesystemFallback::Ordinary).unwrap();
        if saturated {
            let FilesystemIssue::Posted(mut job) = issued else { panic!("eligible cut bypassed host"); };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !owner.finish_combined_filesystem_checkpoint(&mut job).unwrap() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(turn.publication_host().is_none(), "a spent admission ticket cannot start another publication");
            assert_eq!(host.activity().collect::<Vec<_>>(), activity(0, 4));
        } else {
            assert!(matches!(issued, FilesystemIssue::Selected));
            assert_eq!(host.activity().collect::<Vec<_>>(), activity(1, 0));
        }
        assert_eq!(ROOT_CANDIDATES.get() - before, 1);
        assert_eq!(FILE_OBLIGATIONS.get() - prices, 1);
        assert_eq!(owner.generation(), generation + 1);
        drop(turn);
        assert!(!host.transactions().checkpoint_active());
        assert_eq!(host.activity().collect::<Vec<_>>(), activity(0, if saturated { 4 } else { 0 }));
        host.retire().unwrap();
        let owner = reopen(owner);
        assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), b"next");
        assert_eq!(owner.pool().get(DeviceIoClass::Data, key).unwrap().as_deref(), Some(entries[0].1.as_slice()));
    }

    #[test]
    fn mirror_queue_publication_cannot_spend_a_pending_volume_conversion_window() {
        const GRANT: u64 = 1 << 20;
        let policy = PoolRedundancyPolicy::Replicated { copies: 2 };
        let options = StoreOptions::default();
        for (headroom, fits) in [(48 << 10, false), (256 << 10, true)] {
            let dir = tempfile::tempdir().unwrap();
            // Different sizes make the low tail decide for the whole replica.
            let images = [dir.path().join("short"), dir.path().join("long")];
            for (image, capacity) in images.iter().zip([16 << 20, 24 << 20]) {
                OpenOptions::new().create_new(true).write(true).open(image).unwrap()
                    .set_len(capacity).unwrap();
            }
            let mut owner = PoolRuntime::open_block_devices(
                dir.path(), &images, "tank", policy, &options,
            ).unwrap();
            assert!(owner.pool.has_complete_raw_protection_mirror());
            owner.create_dataset_with_root(
                "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
            ).unwrap();
            let grant = DatasetRootUpdate {
                dataset_id: ROOT_DATASET_ID,
                kind: DatasetRootKind::Filesystem,
                semantic_generation: 2,
                bytes: b"grant",
                unwritten_bytes: GRANT,
            };
            owner.publish_metadata_with_roots(&[grant]).unwrap();
            for (name, id) in [("left", 12), ("right", 13)] {
                create_volume(&mut owner, name, id);
            }
            let previous = FilesystemReclaimQueueUpdate {
                dataset_id: ROOT_DATASET_ID, index: filesystem_reclaim_index::MAGIC, pages: &[],
            };
            owner.publish_filesystem_reclaim_queue(previous).unwrap();
            let mut left = owner.open_volume("left").unwrap();
            let mut right = owner.open_volume("right").unwrap();
            let ordinary = owner.held_administrative_payload_bytes().unwrap();
            assert_eq!(owner.held_reclaim_payload_bytes(GRANT).unwrap(), ordinary);
            left.write_blocks(&owner, 0, &[0x23; 4096]).unwrap();
            right.write_blocks(&owner, 0, &[0x24; 4096]).unwrap();
            let ordinary = owner.held_administrative_payload_bytes().unwrap();
            let full_floor = ordinary + GRANT;
            assert_eq!(owner.held_reclaim_payload_bytes(GRANT).unwrap(), full_floor);

            let target = full_floor + headroom;
            let filler = vec![0x5a; 512 << 10];
            for n in 0..96_u64 {
                let credit = owner.pool.raw_data_append_credit().unwrap().unwrap();
                if credit <= target + 2048 {
                    break;
                }
                let len = (credit - target - 768).min(filler.len() as u64) as usize;
                owner.pool.put(DeviceIoClass::Data, ObjectKey::from_name(&n.to_le_bytes()), &filler[..len]).unwrap();
            }
            let credit = owner.pool.raw_data_append_credit().unwrap().unwrap();
            assert!((target - 2048..=target + 2048).contains(&credit), "credit {credit}, target {target}");

            let mut index = filesystem_reclaim_index::MAGIC.to_vec();
            let pages = [0x31, 0x32, 0x33].map(|value| {
                let bytes = vec![value; 42 * 1024];
                let digest = blake3::hash(&bytes);
                index.extend_from_slice(&1024_u16.to_le_bytes());
                index.extend_from_slice(digest.as_bytes());
                (filesystem_reclaim_index::page_key(ROOT_DATASET_ID, digest.as_bytes()), bytes)
            });
            let before = owner.pool.raw_member_next_records();
            let generation = owner.generation();
            let result = owner.publish_filesystem_reclaim_queue(FilesystemReclaimQueueUpdate {
                index: &index, pages: &pages, ..previous
            });
            if fits {
                result.unwrap();
                assert_eq!(owner.generation(), generation + 1);
            } else {
                assert!(matches!(result, Err(PoolRuntimeError::Store(StoreError::NoSpace))), "{result:?}");
                assert_eq!(owner.generation(), generation);
                assert_eq!(owner.pool.raw_member_next_records(), before);
                assert!(!owner.publication_requires_reopen());
            }
            assert_eq!(owner.held_reclaim_payload_bytes(GRANT).unwrap(), full_floor);
            left.flush(&mut owner).unwrap();
            assert_eq!(owner.held_reclaim_payload_bytes(GRANT).unwrap(),
                owner.held_administrative_payload_bytes().unwrap() + GRANT);
            right.flush(&mut owner).unwrap();
            assert_eq!(owner.held_reclaim_payload_bytes(GRANT).unwrap(),
                owner.held_administrative_payload_bytes().unwrap());
            let owner = reopen(owner);
            assert_eq!(owner.filesystem_reserved_bytes(ROOT_DATASET_ID), GRANT);
            assert_eq!(owner.filesystem_reclaim_index(ROOT_DATASET_ID).unwrap().as_deref(),
                Some(if fits { &index } else { previous.index }));
            for (name, value) in [("left", 0x23), ("right", 0x24)] {
                let volume = owner.open_volume(name).unwrap();
                assert_eq!(volume.read_blocks(&owner, 0, 1).unwrap(), [value; 4096]);
            }
        }
    }

    #[test]
    fn raw_retirement_preserves_the_selected_grant_and_pending_writer() {
        const GRANT: u64 = 1 << 20;
        let options = StoreOptions::default();
        for (copies, headroom, fits, pending_write) in [
            (1, 0, false, false), (1, 96 << 10, true, false),
            (2, 0, false, false), (2, 96 << 10, true, false),
            (1, 0, false, true), (1, 96 << 10, true, true),
            (2, 0, false, true), (2, 96 << 10, true, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let members = [dir.path().join("short"), dir.path().join("long")];
            for (member, capacity) in members.iter().take(copies).zip([16 << 20, 24 << 20]) {
                OpenOptions::new().create_new(true).write(true).open(member).unwrap()
                    .set_len(capacity).unwrap();
            }
            let mut owner = PoolRuntime::open_block_devices(
                dir.path(), &members[..copies], "tank", PoolRedundancyPolicy::replicated(copies as u8), &options,
            ).unwrap();
            owner.create_dataset_with_root(
                "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, b"predecessor",
            ).unwrap();
            owner.publish_metadata_with_roots(&[DatasetRootUpdate {
                dataset_id: ROOT_DATASET_ID, kind: DatasetRootKind::Filesystem,
                semantic_generation: 2, bytes: b"grant", unwritten_bytes: GRANT,
            }]).unwrap();
            create_volume(&mut owner, "volume", 12);
            let keys: Vec<_> = (0_u64..32).map(|id| {
                let key = ObjectKey::from_name(&[b"raw retirement test ".as_slice(), &id.to_le_bytes()].concat());
                owner.pool_mut().put(DeviceIoClass::Data, key, b"dead").unwrap();
                key
            }).collect();
            let mut volume = owner.open_volume("volume").unwrap();
            volume.write_blocks(&owner, 0, &[0x35; 4096]).unwrap();
            if !pending_write {
                volume.flush(&mut owner).unwrap();
            }
            assert_eq!(owner.pending_payload.total() != 0, pending_write);
            let floor = owner.held_reclaim_payload_bytes(GRANT).unwrap();
            let target = floor + headroom;
            let filler = vec![0x5a; 512 << 10];
            for n in 0..96_u64 {
                let limit = owner.pool.raw_checkpoint_payload_limit(1).unwrap().unwrap();
                if limit <= target + 2048 {
                    break;
                }
                let len = (limit - target - 768).min(filler.len() as u64) as usize;
                owner.pool_mut().put(DeviceIoClass::Data,
                    ObjectKey::from_name(&n.to_le_bytes()), &filler[..len]).unwrap();
            }
            assert!((target - 2048..=target + 2048)
                .contains(&owner.pool.raw_checkpoint_payload_limit(1).unwrap().unwrap()));
            let before = owner.pool.raw_member_next_records();
            let completed = owner.try_delete_unreachable_raw_batch(&keys, |_| true).unwrap();
            if fits {
                assert_eq!(completed, keys);
                assert!(owner.pool.raw_member_next_records().iter()
                    .all(|(member, next)| *next == before[member] + 5 * keys.len() as u64));
            } else {
                assert!(completed.is_empty());
                assert_eq!(owner.pool.raw_member_next_records(), before);
            }
            assert!(!owner.publication_requires_reopen());
            volume.flush(&mut owner).unwrap();
            drop(volume);
            let cold = reopen(owner);
            assert_eq!(cold.filesystem_reserved_bytes(ROOT_DATASET_ID), GRANT);
            assert_eq!(cold.open_volume("volume").unwrap().read_blocks(&cold, 0, 1).unwrap(), [0x35; 4096]);
            for key in keys {
                assert_eq!(cold.pool.get_with_current_receipt(DeviceIoClass::Data, key).unwrap().is_none(), fits);
            }
        }
    }

    #[test]
    fn filesystem_checkpoint_fallback_refuses_before_staging_its_dependencies() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"previous",
        ).unwrap();
        let previous_queue = FilesystemReclaimQueueUpdate {
            dataset_id: ROOT_DATASET_ID, index: b"previous queue", pages: &[],
        };
        owner.publish_filesystem_reclaim_queue(previous_queue).unwrap();
        use_up_raw_payload_credit(&mut owner);

        let before = owner.pool().raw_member_next_records();
        let generation = owner.generation();
        let key = ObjectKey::from_name(b"filesystem fallback transaction dependency");
        let transaction = [(key, vec![0x67; 256 * 1024])];
        let next_queue = FilesystemReclaimQueueUpdate {
            index: b"next queue", ..previous_queue
        };
        let oversized = vec![0x41; 3 << 20];
        let update = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID, kind: DatasetRootKind::Filesystem,
            semantic_generation: 2, bytes: &oversized, unwritten_bytes: 0,
        };
        assert!(!owner.try_publish_combined_filesystem_checkpoint(&update, Some(next_queue), &transaction).unwrap());
        assert!(matches!(owner.publish_filesystem_checkpoint_fallback(&update, Some(next_queue), &transaction),
            Err(PoolRuntimeError::Store(StoreError::NoSpace))));
        assert_eq!(owner.pool().raw_member_next_records(), before);
        assert_eq!(owner.generation(), generation);
        assert!(!owner.publication_requires_reopen());
        assert!(owner.pool().get(DeviceIoClass::Data, key).unwrap().is_none());
        let mut owner = reopen(owner);
        assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), b"previous");
        assert_eq!(owner.filesystem_reclaim_index(ROOT_DATASET_ID).unwrap().as_deref(), Some(previous_queue.index));

        // The identical dependency fits if there is enough room for the
        // whole selection. No payload claim competes for the metadata reserve.
        owner.publish_filesystem_checkpoint_fallback(&DatasetRootUpdate {
            bytes: b"next", ..update
        }, Some(next_queue), &transaction).unwrap();
        let owner = reopen(owner);
        assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), b"next");
        assert_eq!(owner.filesystem_reclaim_index(ROOT_DATASET_ID).unwrap().as_deref(), Some(next_queue.index));
        assert_eq!(owner.pool().get(DeviceIoClass::Data, key).unwrap().unwrap(), transaction[0].1);
    }

    #[test]
    fn filesystem_checkpoint_fallback_carries_before_spending_the_reserve() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner.create_dataset_with_root(
            "root", ROOT_DATASET_ID, DatasetType::Filesystem, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local, 1, b"previous",
        ).unwrap();
        let prev = FilesystemReclaimQueueUpdate {
            dataset_id: ROOT_DATASET_ID, index: b"previous queue", pages: &[],
        };
        owner.publish_filesystem_reclaim_queue(prev).unwrap();
        owner.pool_mut().set_low_watermark_bytes(0);
        let payload = vec![0x5c; 1 << 20];
        let dead: Vec<_> = (0u64..16).map(|id| {
            let key = ObjectKey::from_name(&[b"fixture predecessor payload".as_slice(), &id.to_le_bytes()].concat());
            owner.pool_mut().put(DeviceIoClass::Data, key, &payload).unwrap();
            key
        }).collect();
        let guard = ObjectKey::from_name(b"filesystem fallback unrelated receipt");
        owner.pool_mut().put(DeviceIoClass::Data, guard, b"unrelated").unwrap();
        assert_eq!(owner.pool_mut().try_delete_unreachable_raw_batch(&dead, |_| true, None).unwrap().len(), dead.len());
        use_up_raw_payload_credit(&mut owner);

        let generation = owner.generation();
        let key = ObjectKey::from_name(b"fallback required dependency");
        let entries = [(key, vec![0xab; 32 * 1024])];
        let update = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID, kind: DatasetRootKind::Filesystem,
            semantic_generation: 2, bytes: b"next", unwritten_bytes: 0,
        };
        let next = FilesystemReclaimQueueUpdate { index: b"next queue", ..prev };
        owner.publish_filesystem_checkpoint_fallback(&update, Some(next), &entries).unwrap();
        assert_eq!(owner.generation(), generation + 1);
        assert!(owner.pool().raw_data_append_credit().unwrap().unwrap() >= 32 * 1024,
            "the fallback spent the reserve without carrying the selected objects");
        let owner = reopen(owner);
        assert_eq!(owner.load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem).unwrap(), update.bytes);
        assert_eq!(owner.filesystem_reclaim_index(ROOT_DATASET_ID).unwrap().as_deref(), Some(next.index));
        assert_eq!(owner.pool().get(DeviceIoClass::Data, key).unwrap().unwrap(), entries[0].1);
        assert_eq!(owner.pool().get(DeviceIoClass::Data, guard).unwrap().as_deref(), Some(&b"unrelated"[..]));
        assert!(owner.pool().get(DeviceIoClass::Data, dead[0]).unwrap().is_none());
    }

    #[test]
    fn filesystem_root_publication_can_finish_inside_payload_reserve() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner
            .create_dataset_with_root(
                "root",
                ROOT_DATASET_ID,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"previous",
            )
            .unwrap();
        use_up_raw_payload_credit(&mut owner);
        assert!(matches!(
            owner.ensure_physical_capacity(1),
            Err(PoolRuntimeError::PhysicalNoSpace { .. })
        ));
        let previous_frontiers = owner.pool().raw_member_next_records();
        let previous_generation = owner.generation();
        let too_large = vec![0x41; 3 << 20];
        let update = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: 2,
            bytes: &too_large,
            unwritten_bytes: 0,
        };
        assert!(matches!(
            owner.publish_metadata_with_roots(&[update]),
            Err(PoolRuntimeError::Store(StoreError::NoSpace))
        ));
        assert_eq!(owner.pool().raw_member_next_records(), previous_frontiers);
        assert_eq!(owner.generation(), previous_generation);
        assert!(!owner.publication_requires_reopen());
        let mut owner = reopen(owner);
        assert_eq!(owner.generation(), previous_generation);
        assert_eq!(
            owner
                .load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem)
                .unwrap(),
            b"previous"
        );
        owner
            .publish_metadata_with_roots(&[DatasetRootUpdate {
                bytes: b"next",
                ..update
            }])
            .unwrap();
        let owner = reopen(owner);
        assert_eq!(owner.generation(), previous_generation + 1);
        assert_eq!(
            owner
                .load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem)
                .unwrap(),
            b"next"
        );
    }

    #[test]
    fn semantic_root_batch_refuses_a_conflicting_immutable_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        owner
            .create_dataset_with_root(
                "root",
                ROOT_DATASET_ID,
                DatasetType::Filesystem,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
                1,
                b"previous",
            )
            .unwrap();
        let next = DatasetRootUpdate {
            dataset_id: ROOT_DATASET_ID,
            kind: DatasetRootKind::Filesystem,
            semantic_generation: 2,
            bytes: b"next",
            unwritten_bytes: 0,
        };
        let key = make_dataset_root_ref(
            next.dataset_id,
            next.kind,
            next.semantic_generation,
            next.bytes,
        )
        .object_key;
        owner
            .pool_mut()
            .put(DeviceIoClass::Data, key, b"occupied")
            .unwrap();
        owner.pool_mut().sync_all().unwrap();
        let old_generation = owner.generation();

        assert!(matches!(
            owner.publish_metadata_with_roots(&[next]),
            Err(PoolRuntimeError::Store(StoreError::ImmutableKeyOccupied { key: occupied }))
                if occupied == key
        ));
        assert_eq!(owner.generation(), old_generation);
        assert!(!owner.publication_requires_reopen());
        let owner = reopen(owner);
        assert_eq!(owner.generation(), old_generation);
        assert_eq!(
            owner
                .load_dataset_root(ROOT_DATASET_ID, DatasetRootKind::Filesystem)
                .unwrap(),
            b"previous",
        );
        let (payload, _) = owner
            .pool()
            .get_with_current_receipt(DeviceIoClass::Data, key)
            .unwrap()
            .unwrap();
        assert_eq!(payload, b"occupied");
    }

    #[test]
    fn catalog_root_join_refuses_each_inexact_binding() {
        let file = DatasetId::from_bytes([1; 16]);
        let vol = DatasetId::from_bytes([2; 16]);
        let orphan = DatasetId::from_bytes([3; 16]);
        let mut catalog = DatasetCatalog::new();
        for (path, id, kind) in [
            ("z-file", file, DatasetType::Filesystem),
            ("a-volume", vol, DatasetType::Volume),
        ] {
            catalog.create(path, id, kind, 1, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local)
                .unwrap();
        }
        let file_root = make_dataset_root_ref(file, DatasetRootKind::Filesystem, 1, b"file");
        let vol_root = make_dataset_root_ref(vol, DatasetRootKind::Volume, 1, b"volume");
        let mut roots = BTreeMap::from([(file, file_root), (vol, vol_root)]);
        assert!(validate_catalog_root_types(&catalog, &roots).is_ok());

        roots.remove(&vol);
        assert!(matches!(validate_catalog_root_types(&catalog, &roots),
            Err(PoolRuntimeError::CorruptRoot("catalog entry has no typed semantic root"))));
        roots.insert(orphan, DatasetRootRef { dataset_id: orphan, ..vol_root });
        assert!(matches!(validate_catalog_root_types(&catalog, &roots),
            Err(PoolRuntimeError::CorruptRoot("typed root has no catalog entry"))));
        roots.remove(&orphan);
        roots.insert(vol, file_root);
        assert!(matches!(validate_catalog_root_types(&catalog, &roots),
            Err(PoolRuntimeError::CorruptRoot("dataset-root table key differs from record identity"))));
        roots.insert(vol, DatasetRootRef { kind: DatasetRootKind::Snapshot, ..vol_root });
        assert!(matches!(validate_catalog_root_types(&catalog, &roots),
            Err(PoolRuntimeError::WrongRootType { dataset_id, expected: DatasetRootKind::Snapshot, actual: DatasetRootKind::Volume })
                if dataset_id == vol));
        roots.insert(vol, vol_root);
        catalog.create("other-name", file, DatasetType::Filesystem, 1, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        assert!(matches!(validate_catalog_root_types(&catalog, &roots),
            Err(PoolRuntimeError::CorruptRoot("duplicate dataset identity in catalog"))));
    }

    #[test]
    fn catalog_projection_detaches_before_edit_and_quotes_the_exact_wire() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([7; 16]);
        owner.create_dataset_with_root("original", id, DatasetType::Filesystem,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local, 1, b"file").unwrap();
        let prior = &owner.root;
        let original = encode_pool_root(prior);
        let mut next = prior.clone();
        assert!(std::ptr::eq(prior.catalog.checked().unwrap(), next.catalog.checked().unwrap()));
        next.catalog.edit().rename("original", "new-name").unwrap();
        assert!(!std::ptr::eq(prior.catalog.checked().unwrap(), next.catalog.checked().unwrap()));
        assert_eq!(prior.catalog.lookup("original").unwrap(), id);
        assert_eq!(encode_pool_root(prior), original);
        assert_eq!(next.catalog.encoded(), next.catalog.value.encode().as_slice());
        assert_ne!(next.catalog.encoded(), prior.catalog.encoded());

        // A shared catalog must never exempt a changed table from validation.
        let mut wrong = prior.clone();
        let mut changed = wrong.dataset_roots.get(&id).unwrap();
        changed.kind = DatasetRootKind::Volume;
        wrong.dataset_roots.insert(id, changed);
        assert!(matches!(owner.validate_root_candidate(&wrong), Err(PoolRuntimeError::WrongRootType { .. })));
        for with_reclaim in [false, true] {
            if with_reclaim { next.filesystem_reclaim_indexes.insert(id, [3; 32]); }
            let quoted = next.encoded_len();
            let bytes = encode_pool_root(&next);
            assert_eq!(quoted, bytes.len());
            let wire = pool_root_wire::Root::decode_layout(&bytes, true).unwrap();
            assert_eq!(wire.catalog, next.catalog.value.encode().as_slice());
            assert_eq!(wire.properties, next.pool_properties.value.to_key_value_blob().as_slice());
            assert_eq!(wire.reclaim_indexes.len(), if with_reclaim { 48 } else { 0 });
            assert_eq!(encode_pool_root(&decode_pool_root(&bytes).unwrap()), bytes);
        }
    }

    #[test]
    fn duplicate_catalog_id_cannot_be_published_or_imported() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([7; 16]);
        owner.create_dataset_with_root("original", id, DatasetType::Filesystem,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local, 1, b"original").unwrap();
        let generation = owner.generation();
        let mut bad = owner.root.clone();
        bad.catalog.edit().create("alias", id, DatasetType::Filesystem, 1,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        assert!(matches!(decode_pool_root(&encode_pool_root(&bad)),
            Err(PoolRuntimeError::CorruptRoot("duplicate dataset identity in catalog"))));
        *owner.dataset_catalog_mut().unwrap() = bad.catalog.value.as_ref().clone();
        assert!(matches!(owner.publish_metadata(),
            Err(PoolRuntimeError::CorruptRoot("duplicate dataset identity in catalog"))));
        assert_eq!(owner.generation(), generation);
        assert!(!owner.publication_requires_reopen());
        let owner = reopen(owner);
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.dataset_catalog().lookup("original").unwrap(), id);
        assert_eq!(owner.load_dataset_root(id, DatasetRootKind::Filesystem).unwrap(), b"original");
        assert!(owner.dataset_catalog().lookup("alias").is_err());
    }

    #[test]
    fn staged_catalog_cannot_adopt_a_live_filesystem_incarnation() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let id = DatasetId::from_bytes([7; 16]);
        let selected = owner.create_dataset_with_root("before", id, DatasetType::Filesystem,
            Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local, 1, b"original").unwrap();
        let generation = owner.generation();

        let catalog = owner.dataset_catalog_mut().unwrap();
        catalog.destroy("before").unwrap();
        catalog.create("after", id, DatasetType::Filesystem, 2, Vec::new(),
            DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        assert!(matches!(owner.publish_metadata(), Err(PoolRuntimeError::CorruptRoot(
            "staged catalog reuses a selected dataset incarnation"))));
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.dataset_root(id), Some(selected));
        assert!(!owner.publication_requires_reopen());
    }

    #[test]
    fn canonical_wire_joins_sparse_reservations_in_dataset_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let first = DatasetId::from_bytes([1; 16]);
        let gap = DatasetId::from_bytes([2; 16]);
        let last = DatasetId::from_bytes([3; 16]);
        for (path, id) in [("last", last), ("first", first), ("gap", gap)] {
            owner.create_dataset_with_root(path, id, DatasetType::Filesystem, Vec::new(),
                DatasetFlags::NONE, SyncGuarantee::Local, 1, b"unchanged").unwrap();
        }
        let mut next = owner.root.clone();
        next.file_reservations.set(first, 4096).unwrap();
        next.file_reservations.set(last, 8192).unwrap();
        let wire = encode_pool_root(&next);
        let image = next.encode_for_selection();
        assert_eq!(image.as_slice(), wire.as_slice());
        let digest = *blake3::hash(&wire).as_bytes();
        assert_eq!(image.digest(), digest);
        assert_eq!(next.encoded_selection, Some((next.generation, wire.len(), digest)));
        let decoded = decode_pool_root(&wire).unwrap();
        assert_eq!(decoded.file_reservations.total, 12288);
        assert_eq!(decoded.file_reservations.bytes.get(&first), Some(&4096));
        assert_eq!(decoded.file_reservations.bytes.get(&gap), None);
        assert_eq!(decoded.file_reservations.bytes.get(&last), Some(&8192));
    }

    #[test]
    fn checked_candidate_cannot_rebase_to_a_different_import() {
        let left_dir = tempfile::tempdir().unwrap();
        let right_dir = tempfile::tempdir().unwrap();
        let left = runtime(left_dir.path());
        let right = runtime(right_dir.path());
        let RootClosure { mut next, .. } = left.next_metadata_with_roots_and_reclaim(&[], None, &[]).unwrap();
        left.check_root_for_selection(&mut next).unwrap();
        assert_eq!(left.generation(), right.generation());
        assert!(matches!(right.check_root_for_selection(&mut next), Err(PoolRuntimeError::CorruptRoot(
            "checked canonical predecessor changed"))));
    }

    #[test]
    fn invalid_metadata_candidate_does_not_change_live_root() {
        let dir = tempfile::tempdir().unwrap();
        let mut owner = runtime(dir.path());
        let generation = owner.generation();
        let mut candidate = owner.dataset_catalog().clone();
        candidate
            .create(
                "missing-root",
                DatasetId::from_bytes([7; 16]),
                DatasetType::Filesystem,
                1,
                Vec::new(),
                DatasetFlags::NONE,
                SyncGuarantee::Local,
            )
            .unwrap();
        *owner.dataset_catalog_mut().unwrap() = candidate;
        assert!(matches!(
            owner.publish_metadata(),
            Err(PoolRuntimeError::CorruptRoot(
                "catalog entry has no typed semantic root"
            ))
        ));
        assert_eq!(owner.generation(), generation);
        assert!(owner.dataset_catalog().lookup("missing-root").is_ok());

        owner
            .dataset_catalog_mut()
            .unwrap()
            .destroy("missing-root")
            .unwrap();
        owner.publish_metadata().unwrap();
        assert!(owner.dataset_catalog().lookup("missing-root").is_err());
    }

    #[test]
    fn volume_root_size_is_independent_of_allocated_chunk_count() {
        let empty = VolumeRoot {
            geometry: VolumeGeometry::new(4096).unwrap(),
            generation: 1,
            resize_generation: 1,
            snapshot_generation: 0,
            map_root: None,
        };
        let populated = VolumeRoot {
            map_root: Some(ImmutableObjectRef {
                object_key: ObjectKey::from_bytes32([1; 32]),
                digest: [2; 32],
            }),
            ..empty.clone()
        };
        assert_eq!(
            encode_volume_root(&empty).len(),
            encode_volume_root(&populated).len()
        );
    }
}
