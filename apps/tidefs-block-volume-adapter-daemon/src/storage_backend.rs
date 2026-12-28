// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#[cfg(target_os = "linux")]
#[path = "storage_backend/live_named_pack.rs"]
mod live_named_pack;
#[cfg(target_os = "linux")]
pub use live_named_pack::{NamedPackAction, NamedPackControl, NamedPackObservation};

use std::fmt;
use std::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard, TryLockError, TryLockResult};
use std::time::{Duration, Instant};

use tidefs_block_volume_adapter_core::{
    BlockRangeRecord, BlockVolumeCompletionClass, BlockVolumeFileImage, BlockVolumeFileImageError,
    BlockVolumeGeometryRecord, BlockVolumeRequestClass,
};
use tidefs_cluster::{
    cluster_lease_renewal_at, ClusterLeaseGrant, ClusterLeaseSession, PoolLeaseToken,
};
use tidefs_pool_runtime::{ExternalMutationDeadline, ParkedLocalVolumeFlush, PoolVolume, PreparedStandalonePair};

/// Geometry consumed by the Linux block carrier.
///
/// Dataset identity deliberately does not cross this boundary. The durable
/// Pool engine owns the canonical 128-bit `DatasetId`; ublk needs only the
/// exact committed capacity and topology used to project a block device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockDeviceGeometry {
    pub block_size_bytes: usize,
    pub block_count: usize,
    pub discard_granularity_blocks: usize,
    pub logical_sector_size: u64,
    pub physical_sector_size: u64,
    pub optimal_io_size: u64,
    pub alignment_offset: u64,
    pub min_io_size: u64,
}

impl BlockDeviceGeometry {
    #[must_use]
    pub const fn capacity_bytes(self) -> Option<usize> {
        self.block_size_bytes.checked_mul(self.block_count)
    }

    #[must_use]
    pub const fn admits_discard(self) -> bool {
        self.discard_granularity_blocks > 0
    }

    pub fn from_pool(geometry: tidefs_pool_runtime::VolumeGeometry) -> Result<Self, BackendError> {
        let block_size_bytes = usize::try_from(geometry.block_size_bytes)
            .map_err(|_| BackendError::Other("volume block size exceeds host usize".into()))?;
        let block_count = usize::try_from(geometry.block_count())
            .map_err(|_| BackendError::Other("volume block count exceeds host usize".into()))?;
        let discard_granularity_blocks =
            usize::try_from(geometry.discard_granularity_bytes / geometry.block_size_bytes)
                .map_err(|_| {
                    BackendError::Other("discard granularity exceeds host usize".into())
                })?;
        Ok(Self {
            block_size_bytes,
            block_count,
            discard_granularity_blocks,
            logical_sector_size: u64::from(geometry.logical_sector_size),
            physical_sector_size: u64::from(geometry.physical_sector_size),
            optimal_io_size: u64::from(geometry.optimal_io_size),
            alignment_offset: 0,
            min_io_size: u64::from(geometry.block_size_bytes),
        })
    }
}

impl From<BlockVolumeGeometryRecord> for BlockDeviceGeometry {
    fn from(geometry: BlockVolumeGeometryRecord) -> Self {
        Self {
            block_size_bytes: geometry.block_size_bytes,
            block_count: geometry.block_count,
            discard_granularity_blocks: geometry.discard_granularity_blocks,
            logical_sector_size: geometry.logical_sector_size,
            physical_sector_size: geometry.physical_sector_size,
            optimal_io_size: geometry.optimal_io_size,
            alignment_offset: geometry.alignment_offset,
            min_io_size: geometry.min_io_size,
        }
    }
}

/// Keep the delivery charge with the bytes, including if a caller moves
/// the payload out of the result before performing the user copy.
pub struct BackendReadPayload {
    bytes: Vec<u8>,
    #[cfg(target_os = "linux")]
    _delivery: Option<Arc<tidefs_local_object_store::host_io::ReadScratch>>,
}

impl BackendReadPayload {
    /// A locally attached guest without a host registration transfers its
    /// owned buffer to the socket transport. Hosted reads must retain the
    /// complete payload through delivery and cannot use this conversion.
    pub fn into_unhosted_bytes(self) -> Result<Vec<u8>, Self> {
        #[cfg(target_os = "linux")]
        if self._delivery.is_some() {
            return Err(self);
        }
        Ok(self.bytes)
    }
}

impl From<Vec<u8>> for BackendReadPayload {
    fn from(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            #[cfg(target_os = "linux")]
            _delivery: None,
        }
    }
}

impl std::ops::Deref for BackendReadPayload {
    type Target = [u8];
    fn deref(&self) -> &[u8] { &self.bytes }
}

impl std::fmt::Debug for BackendReadPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackendReadPayload").field("len", &self.len()).finish_non_exhaustive()
    }
}

/// Result of a backend read operation.
#[derive(Debug)]
pub struct BackendReadResult {
    pub completion_class: BlockVolumeCompletionClass,
    pub payload: Option<BackendReadPayload>,
}

/// Result of a backend write operation.
#[derive(Debug)]
pub struct BackendWriteResult {
    pub completion_class: BlockVolumeCompletionClass,
}

/// Errors that a block-volume storage backend can return.
#[derive(Debug)]
#[allow(dead_code)]
pub enum BackendError {
    Io(std::io::Error),
    OutOfBounds,
    MisalignedRange,
    BackingStoreUnavailable,
    PayloadTooShort,
    NoSpace,
    AlreadyExported,
    ReadOnly,
    InvalidClusterAuthority(&'static str),
    ClusterAuthorityExpired,
    Other(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::OutOfBounds => write!(f, "out of bounds"),
            Self::MisalignedRange => write!(f, "misaligned range"),
            Self::BackingStoreUnavailable => write!(f, "backing store unavailable"),
            Self::PayloadTooShort => write!(f, "payload too short"),
            Self::NoSpace => write!(f, "no space left on device"),
            Self::AlreadyExported => write!(f, "block volume is already actively exported"),
            Self::ReadOnly => write!(f, "read-only block volume"),
            Self::InvalidClusterAuthority(reason) => {
                write!(f, "invalid clustered block authority: {reason}")
            }
            Self::ClusterAuthorityExpired => {
                write!(
                    f,
                    "clustered block writer authority expired; reopen required"
                )
            }
            Self::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl From<std::io::Error> for BackendError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

#[path = "canonical_volume.rs"]
mod canonical_volume;
// The standalone binary also compiles this module; only library clients use this export.
#[allow(unused_imports)]
pub use canonical_volume::CanonicalVolumeBackend;

/// Abstraction over a block-volume storage backend.
///
/// The backend translates block-number ranges into reads and writes against
/// the concrete storage layer (file image, object store, or future backends).
pub trait BlockVolumeStorageBackend {
    /// Offer a turn between batches. Keep any error for the next barrier.
    fn service_writeback(&mut self, _idle: bool) {}

    /// Use the original serving export for one pending administrative turn.
    #[cfg(target_os = "linux")]
    fn serve_named_pack_request(&mut self, _: u32) {}
    /// A fixed-size fresh-device session: no kernel recovery or request reissue
    /// after server loss. The reported byte ceiling applies to all requests.
    fn fresh_only_max_io(&self) -> Option<u32> {
        None
    }
    /// Fresh ordinary Pool volumes accept contiguous requests up to the
    /// existing device byte limit, independently of discard granularity.
    fn accepts_whole_pool_requests(&self) -> bool {
        false
    }
    /// Every successful mutating request is already power-loss durable.
    /// A Linux write-through device needs no separate flush for those writes.
    fn writes_through(&self) -> bool {
        false
    }
    /// Maintain any external writer authority while the ublk owner is live.
    /// Implementations must fence their data path before returning an error.
    fn maintain_writer_authority(&mut self) -> Result<(), BackendError> {
        Ok(())
    }

    /// Read one or more blocks starting at `start_block`.
    fn read_blocks(
        &self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<BackendReadResult, BackendError>;

    /// Write `payload` to contiguous blocks starting at `start_block`.
    fn write_blocks(
        &mut self,
        start_block: usize,
        payload: &[u8],
        block_size_bytes: usize,
    ) -> Result<BackendWriteResult, BackendError>;

    /// Flush pending writes. Return the generation confirmed by this operation,
    /// or `None` when the backend does not report generations.
    fn flush(&mut self) -> Result<Option<u64>, BackendError>;

    /// Called only at the final shutdown barrier after stopping the device and
    /// draining requests. Default backends need their usual durability flush.
    fn final_flush(&mut self) -> Result<(), BackendError> {
        self.flush().map(|_| ())
    }

    /// Discard a range of blocks (may be a no-op for some backends).
    fn discard_blocks(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError>;

    /// Zero a range of blocks.
    fn write_zeroes(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError>;

    /// Honor Linux NOUNMAP when this backend tracks sparse mappings.
    fn write_zeroes_no_unmap(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError> {
        self.write_zeroes(start_block, block_count, block_size_bytes)
    }

    /// Return the block volume geometry.
    fn geometry(&self) -> BlockDeviceGeometry;

    /// Whether this backend is read-only (default: false).
    /// When true, write/flush/discard/write-zeroes are rejected with EROFS.
    fn is_read_only(&self) -> bool {
        false
    }

    /// Resize the backing storage to a new block count.
    ///
    /// After this call succeeds, the caller must issue ublk UPDATE_SIZE to
    /// notify the kernel block layer of the capacity change.
    ///
    /// Default implementation returns `Err(BackendError::Other(...))` —
    /// backends that support online resize must override.
    fn resize_to(&mut self, _new_block_count: usize) -> Result<(), BackendError> {
        Err(BackendError::Other(
            "resize not supported by this backend".into(),
        ))
    }

    /// Lend the backing file only if direct ring I/O is supported.
    fn direct_backing_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        None
    }
}

// ── BlockVolumeFileImage backend ────────────────────────────────────────

#[path = "image_write.rs"]
mod image_write;

fn write_image(
    image: &mut BlockVolumeFileImage,
    start: usize,
    data: &[u8],
    unit: usize,
) -> std::io::Result<BackendWriteResult> {
    let size = image.geometry.block_size_bytes;
    if !image_write::admit(size, unit, data.len()) {
        return Ok(BackendWriteResult {
            completion_class: BlockVolumeCompletionClass::RefusedMisalignedRange,
        });
    }
    let range = BlockRangeRecord::new(start, data.len() / size);
    let previous = image.dirty_epochs.len();
    let plan = image.write_blocks(start, data).map_err(|e| match e {
        BlockVolumeFileImageError::Io(e) => e,
        _ => std::io::Error::from_raw_os_error(libc::EIO),
    })?;
    if plan.completion_class == BlockVolumeCompletionClass::Completed
        && !image_write::good(
            range,
            data.len(),
            &plan,
            image.dirty_epochs.get(previous..).unwrap_or(&[]),
        )
    {
        return Err(std::io::Error::from_raw_os_error(libc::EIO));
    }
    Ok(BackendWriteResult {
        completion_class: plan.completion_class,
    })
}

#[path = "image_read.rs"]
mod image_read;

fn read_image(
    image: &BlockVolumeFileImage,
    range: BlockRangeRecord,
    want: Option<usize>,
) -> Result<BackendReadResult, BlockVolumeFileImageError> {
    let (plan, payload) = image.read_blocks(range)?;
    Ok(image_read::resolve(range, want, &plan, payload))
}

#[path = "image_range.rs"]
mod image_range;

fn apply_image_range(
    image: &mut BlockVolumeFileImage,
    op: BlockVolumeRequestClass,
    range: BlockRangeRecord,
    block_size: usize,
) -> std::io::Result<()> {
    if block_size == 0 || block_size != image.geometry.block_size_bytes {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    }
    let intents = image.discard_intents.len();
    let epochs = image.dirty_epochs.len();
    let plan = match op {
        BlockVolumeRequestClass::Discard => image.discard_blocks(range),
        BlockVolumeRequestClass::WriteZeroes => image.write_zeroes(range),
        _ => return Err(std::io::Error::from_raw_os_error(libc::EINVAL)),
    }
    .map_err(|e| match e {
        BlockVolumeFileImageError::Io(e) => e,
        _ => std::io::Error::from_raw_os_error(libc::EIO),
    })?;
    image_range::check(
        op,
        range,
        &plan,
        block_size,
        image.discard_intents.get(intents..).unwrap_or(&[]),
        image.dirty_epochs.get(epochs..).unwrap_or(&[]),
    )
}

impl BlockVolumeStorageBackend for BlockVolumeFileImage {
    fn read_blocks(
        &self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<BackendReadResult, BackendError> {
        if block_size_bytes == 0 || block_size_bytes != self.geometry.block_size_bytes {
            return Err(BackendError::MisalignedRange);
        }
        read_image(
            self,
            BlockRangeRecord::new(start_block, block_count),
            block_count.checked_mul(block_size_bytes),
        )
        .map_err(|e| match e {
            BlockVolumeFileImageError::Io(e) => BackendError::Io(e),
            _ => BackendError::OutOfBounds,
        })
    }

    fn write_blocks(
        &mut self,
        start_block: usize,
        payload: &[u8],
        block_size_bytes: usize,
    ) -> Result<BackendWriteResult, BackendError> {
        write_image(self, start_block, payload, block_size_bytes).map_err(BackendError::Io)
    }

    fn flush(&mut self) -> Result<Option<u64>, BackendError> {
        self.flush().map_err(|e| match e {
            BlockVolumeFileImageError::Io(io) => BackendError::Io(io),
            _ => BackendError::Other("flush failed".into()),
        })?;
        Ok(None)
    }

    fn discard_blocks(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError> {
        apply_image_range(
            self,
            BlockVolumeRequestClass::Discard,
            BlockRangeRecord::new(start_block, block_count),
            block_size_bytes,
        )
        .map_err(BackendError::Io)
    }

    fn write_zeroes(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError> {
        apply_image_range(
            self,
            BlockVolumeRequestClass::WriteZeroes,
            BlockRangeRecord::new(start_block, block_count),
            block_size_bytes,
        )
        .map_err(BackendError::Io)
    }

    fn geometry(&self) -> BlockDeviceGeometry {
        self.geometry.into()
    }

    fn is_read_only(&self) -> bool {
        BlockVolumeFileImage::is_read_only(self)
    }

    fn direct_backing_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        // Direct I/O bypasses the worker’s mutation checks.
        (!self.is_read_only()).then(|| std::os::fd::AsFd::as_fd(self))
    }

    fn resize_to(&mut self, new_block_count: usize) -> Result<(), BackendError> {
        let new_geometry = self.geometry.with_block_count(new_block_count);
        self.resize_to(new_geometry).map_err(|e| match e {
            BlockVolumeFileImageError::Io(err) => BackendError::Io(err),
            other => BackendError::Other(format!("resize file image: {other}")),
        })?;
        Ok(())
    }
}

/// Shared neutral Pool owner used by a standalone block export and its
/// live-owner control endpoint.
pub type PoolRuntime = tidefs_pool_runtime::PoolRuntime;
pub type SharedPoolRuntime = Arc<StandalonePoolRuntime>;

pub struct StandalonePoolRuntime {
    owner: Mutex<PoolRuntime>,
    #[cfg(target_os = "linux")]
    host: std::sync::OnceLock<tidefs_local_object_store::host_io::HostIo>,
    ready: Mutex<ReadyVolumeFlush>,
    early_serial: Mutex<()>,
    pack_before_wait: bool,
    pack_populated_before_wait: bool,
}

impl StandalonePoolRuntime {
    pub fn new(runtime: PoolRuntime) -> Self {
        // An import-time hint for private packing, never publication authority.
        let pack_before_wait = runtime.can_protect_coupled_raw_root();
        // A complete mirror uses guarded map reads even after packing.
        let pack_populated_before_wait = pack_before_wait && !runtime.can_protect_ordinary_root();
        Self {
            owner: Mutex::new(runtime),
            #[cfg(target_os = "linux")]
            host: std::sync::OnceLock::new(),
            ready: Mutex::new(ReadyVolumeFlush::Idle),
            early_serial: Mutex::new(()),
            pack_before_wait,
            pack_populated_before_wait,
        }
    }

    /// Register the admitted standalone import once, before publishing any
    /// carrier or live owner. Sibling exports borrow this exact registration.
    /// The caller retains the returned handle until all carriers drain.
    #[cfg(target_os = "linux")]
    pub fn join_host_io(&self, writable: bool) -> std::io::Result<Option<tidefs_local_object_store::host_io::HostIo>> {
        let mut owner = self.owner.lock().map_err(|_| std::io::Error::other("standalone Pool owner poisoned"))?;
        if self.host.get().is_some() || owner.publication_requires_reopen() {
            return Err(std::io::Error::other("standalone Pool cannot register another host"));
        }
        if !owner.pool().hosted_volume_read_layout_supported() { return Ok(None); }
        let host = owner.register_serving_host(None, writable)?;
        if let Err(duplicate) = self.host.set(host.clone()) {
            duplicate.retire()?;
            return Err(std::io::Error::other("duplicate host registration"));
        }
        Ok(Some(host))
    }

    /// The caller stopped the carrier, maintenance and mutating admin.
    /// A reply-only client can still retain an Arc to this runtime.
    #[cfg(target_os = "linux")]
    pub fn retire_host_io(&self) -> std::io::Result<()> {
        let owner = self.owner.lock().map_err(|_| std::io::Error::other("standalone Pool owner poisoned"))?;
        if owner.publication_requires_reopen() {
            return Err(std::io::Error::other("standalone Pool needs recovery"));
        }
        if let Some(host) = self.host.get() {
            drop(owner);
            host.retire()
        } else {
            owner.pool().retire_unspent_host_io()
        }
    }

    /// Keep the owner available during provider I/O. Before reservation
    /// the manager yields to a busy owner; afterwards joining is mandatory.
    /// None means no turn, not a successful retry of a prior failure.
    pub fn try_service_idle(&self) -> Option<Result<(), (tidefs_pool_runtime::PoolRuntimeError, bool)>> {
        use tidefs_pool_runtime::PoolRuntimeError;
        let acquire = || match self.try_lock() {
            Ok(owner) if owner.publication_requires_reopen() => Err(PoolRuntimeError::PublicationRequiresReopen),
            Ok(owner) => Ok(Some(owner)),
            Err(std::sync::TryLockError::WouldBlock) => Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => Err(PoolRuntimeError::PublicationRequiresReopen),
        };
        let mut owner = match acquire() {
            Ok(owner) => owner?,
            Err(error) => return Some(Err((error, false))),
        };
        let classify = |owner: &PoolRuntime, error: PoolRuntimeError| {
            let retry = owner.raw_retirement_retryable(&error);
            (error, retry)
        };
        #[cfg(target_os = "linux")]
        if let Some(host) = self.host.get() {
            let turn = host.transactions().try_maintenance()?;
            let plan = match owner.prepare_standalone_raw_idle(&turn) {
                Ok(plan) => plan?,
                Err(error) => return Some(Err(classify(&owner, error))),
            };
            drop(owner);
            drop(turn);
            let observed = match plan.read(host) {
                Ok(observed) => observed?,
                Err(error) => {
                    // No destination exists. Keep a real observation error
                    // even if the owner is now busy. The next attempt must
                    // independently reacquire and recheck the owner.
                    let retry = !host.lost() && match acquire() {
                        Ok(Some(owner)) => owner.raw_retirement_retryable(&error),
                        Ok(None) => matches!(&error, PoolRuntimeError::Store(error)
                            if error.raw_retirement_transfer_retryable()),
                        Err(fence) => return Some(Err((fence, false))),
                    };
                    return Some(Err((error, retry)));
                }
            };
            let mut current = match acquire() {
                Ok(owner) => owner?,
                Err(error) => return Some(Err((error, false))),
            };
            let turn = host.transactions().try_maintenance()?;
            let mut work = match current.reserve_consolidate_raw_idle_window(observed, turn) {
                Ok(work) => work?,
                Err(error) => return Some(Err(classify(&current, error))),
            };
            drop(current);
            work.run();
            // This is the original owner, not a second admission. No
            // foreground wait holds this mutex on behalf of the cut.
            let mut current = match self.lock() {
                Ok(owner) => owner,
                Err(poisoned) => {
                    drop(work);
                    let error = poisoned.into_inner().fence_hosted_filesystem_checkpoint("poisoned standalone relocation owner");
                    return Some(Err((error, false)));
                }
            };
            return match current.finish_consolidate_raw_idle_window(work) {
                Ok(0) => None,
                Ok(_) => Some(Ok(())),
                Err(error) => Some(Err(classify(&current, error))),
            };
        }
        Some(owner.service_standalone_raw_idle().map_err(|error| classify(&owner, error)))
    }

    /// Stop this import when provider custody becomes uncertain.
    #[cfg(target_os = "linux")]
    pub fn ensure_host_live(&self) -> Result<(), BackendError> {
        if self.host.get().is_some_and(|host| host.lost()) {
            let mut owner = self.owner.lock().map_err(|_| poisoned_pool_owner())?;
            self.check_host_under_owner(&mut owner)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn check_host_under_owner(&self, owner: &mut PoolRuntime) -> Result<(), BackendError> {
        if self.host.get().is_some_and(|host| host.lost()) {
            let _ = owner.fence_hosted_filesystem_checkpoint("standalone volume host I/O lost");
            return Err(map_pool_runtime_error(tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen));
        }
        Ok(())
    }

    pub fn lock(&self) -> LockResult<MutexGuard<'_, PoolRuntime>> {
        let guard = self.owner.lock()?;
        #[cfg(target_os = "linux")]
        let guard = self.observe_lost_host(guard);
        Ok(guard)
    }

    pub fn try_lock(&self) -> TryLockResult<MutexGuard<'_, PoolRuntime>> {
        let guard = self.owner.try_lock()?;
        #[cfg(target_os = "linux")]
        let guard = self.observe_lost_host(guard);
        Ok(guard)
    }

    #[cfg(target_os = "linux")]
    fn observe_lost_host<'a>(&self, mut guard: MutexGuard<'a, PoolRuntime>) -> MutexGuard<'a, PoolRuntime> {
        // Live-owner administration also uses these guards. A lost host
        // must not leave the underlying Pool writable for those callers.
        let _ = self.check_host_under_owner(&mut guard);
        guard
    }
}

// Only the leader waiting for the Pool owner opens a slot. One follower
// may move its exclusively held export into it, then wait for its result.
// Later arrivals stay on the ordinary path until selection ends. No slot lock is held
// across a Pool lock, member I/O or a reply wait.
enum ReadyVolumeFlush {
    Idle,
    Open,
    Paired(Arc<VolumeFlushReply>),
    Publishing,
    // The pair declined before the follower offered. Keep its slot charged
    // until the follower returns its private pack and the leader finishes.
    Draining { follower: Arc<VolumeFlushReply>, leader_live: bool },
}

// Clear the slot on leader unwind, including during private preparation.
struct ReadyFlushLeader<'a>(&'a Mutex<ReadyVolumeFlush>);

impl ReadyFlushLeader<'_> {
    fn take_ready(&self) -> Option<WaitingVolumeFlush> {
        let mut ready = self.0.lock().unwrap();
        let ReadyVolumeFlush::Paired(reply) =
            std::mem::replace(&mut *ready, ReadyVolumeFlush::Publishing)
        else { return None; };
        let mut peer = WaitingVolumeFlush { volume: None, reply, deadline: None };
        peer.receive_ready(&mut ready).then_some(peer)
    }

    fn can_transfer_to_serial(&self) -> bool {
        matches!(*self.0.lock().unwrap(), ReadyVolumeFlush::Publishing)
    }
}

impl Drop for ReadyFlushLeader<'_> {
    fn drop(&mut self) {
        let mut ready = self.0.lock().unwrap();
        if let ReadyVolumeFlush::Draining { leader_live, .. } = &mut *ready {
            *leader_live = false;
            return;
        }
        let parked = std::mem::replace(&mut *ready, ReadyVolumeFlush::Idle);
        drop(ready);
        if let ReadyVolumeFlush::Paired(reply) = parked {
            drop(WaitingVolumeFlush { volume: None, reply, deadline: None });
        }
    }
}

#[derive(Default)]
enum VolumeFlushHandoff {
    #[default]
    Idle,
    Packing,
    Offered(ParkedLocalVolumeFlush, Instant),
    Publishing,
    Serial,
    Abandoned,
    Returned(ParkedLocalVolumeFlush, Option<Result<(), BackendError>>),
}

#[derive(Default)]
struct VolumeFlushReply {
    state: Mutex<VolumeFlushHandoff>,
    ready: Condvar,
}

impl VolumeFlushReply {
    fn complete(&self, volume: ParkedLocalVolumeFlush, result: Option<Result<(), BackendError>>) {
        *self.state.lock().unwrap() = VolumeFlushHandoff::Returned(volume, result);
        self.ready.notify_one();
    }

    fn take_until(&self, deadline: Instant) -> (ParkedLocalVolumeFlush, Option<Result<(), BackendError>>) {
        let mut state = self.state.lock().unwrap();
        loop {
            match &*state {
                VolumeFlushHandoff::Returned(..) => {
                    let VolumeFlushHandoff::Returned(volume, result) = std::mem::take(&mut *state)
                        else { unreachable!("ready reply") };
                    return (volume, result);
                }
                VolumeFlushHandoff::Offered(..) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        let VolumeFlushHandoff::Offered(volume, _) =
                            std::mem::replace(&mut *state, VolumeFlushHandoff::Abandoned)
                            else { unreachable!("unclaimed follower") };
                        return (volume, Some(Err(volume_flush_refused())));
                    }
                    (state, _) = self.ready.wait_timeout(state, left).unwrap();
                }
                // The leader owns the export, including through a started
                // synchronous selector. Only its final return can release it.
                VolumeFlushHandoff::Publishing => state = self.ready.wait(state).unwrap(),
                _ => unreachable!("follower lost its ownership disposition"),
            }
        }
    }
}

// A follower that unwinds during packing abandons the offer. If it was
// declined, keep the slot charged while this queue still owns its pack.
struct FollowerPacking<'a> {
    ready: &'a Mutex<ReadyVolumeFlush>,
    reply: &'a Arc<VolumeFlushReply>,
}

impl Drop for FollowerPacking<'_> {
    fn drop(&mut self) {
        let mut ready = self.ready.lock().unwrap();
        if let ReadyVolumeFlush::Draining { follower, leader_live } = &*ready {
            if Arc::ptr_eq(follower, self.reply) {
                *ready = if *leader_live { ReadyVolumeFlush::Publishing } else { ReadyVolumeFlush::Idle };
            }
        }
        let mut state = self.reply.state.lock().unwrap();
        if matches!(*state, VolumeFlushHandoff::Packing) {
            *state = VolumeFlushHandoff::Abandoned;
        }
    }
}

// If the publishing thread unwinds, return the borrowed export with an
// error rather than leave another Linux queue unable to drain.
struct WaitingVolumeFlush {
    volume: Option<ParkedLocalVolumeFlush>,
    reply: Arc<VolumeFlushReply>,
    deadline: Option<Instant>,
}

impl WaitingVolumeFlush {
    fn receive_ready(&mut self, ready: &mut ReadyVolumeFlush) -> bool {
        let mut state = self.reply.state.lock().unwrap();
        match &*state {
            VolumeFlushHandoff::Packing => {
                *state = VolumeFlushHandoff::Serial;
                *ready = ReadyVolumeFlush::Draining { follower: Arc::clone(&self.reply), leader_live: true };
                false
            }
            VolumeFlushHandoff::Offered(..) => {
                let VolumeFlushHandoff::Offered(volume, deadline) =
                    std::mem::replace(&mut *state, VolumeFlushHandoff::Publishing)
                else { unreachable!("ready follower offer"); };
                if Instant::now() >= deadline {
                    *state = VolumeFlushHandoff::Returned(volume, Some(Err(volume_flush_refused())));
                    self.reply.ready.notify_one();
                    return false;
                }
                self.deadline = Some(deadline);
                self.volume = Some(volume);
                true
            }
            VolumeFlushHandoff::Abandoned => false,
            _ => unreachable!("unexpected follower state at owner admission"),
        }
    }

    fn complete(mut self, result: Option<Result<(), BackendError>>) {
        self.reply.complete(self.volume.take().expect("waiting export"), result);
    }
}

impl Drop for WaitingVolumeFlush {
    fn drop(&mut self) {
        if let Some(volume) = self.volume.take() {
            self.reply.complete(volume, Some(Err(poisoned_pool_owner())));
            return;
        }
        let mut state = self.reply.state.lock().unwrap();
        if matches!(*state, VolumeFlushHandoff::Packing | VolumeFlushHandoff::Offered(..)) {
            if let VolumeFlushHandoff::Offered(volume, _) = std::mem::replace(&mut *state, VolumeFlushHandoff::Abandoned) {
                *state = VolumeFlushHandoff::Returned(volume, Some(Err(poisoned_pool_owner())));
                self.reply.ready.notify_one();
            }
        }
    }
}

pub type PoolVolumeSnapshotSummary = tidefs_pool_runtime::VolumeSnapshotSummary;

enum PoolVolumeOwner {
    Standalone(SharedPoolRuntime),
    Mounted(tidefs_local_filesystem::SharedPoolDatasetOwner),
}

#[cfg(target_os = "linux")]
impl PoolVolumeOwner {
    fn host_io(&self) -> Option<&tidefs_local_object_store::host_io::HostIo> {
        match self {
            Self::Standalone(runtime) => runtime.host.get(),
            Self::Mounted(owner) => owner.host_io(),
        }
    }

    fn ensure_host_live(&self) -> Result<(), BackendError> {
        match self {
            Self::Standalone(runtime) => runtime.ensure_host_live(),
            Self::Mounted(owner) => owner.ensure_volume_host_live().map_err(map_filesystem_error),
        }
    }

    fn check_volume_host_live(&self) -> Result<(), BackendError> {
        match self {
            Self::Standalone(runtime) if runtime.host.get().is_some_and(|host| host.lost()) => {
                if let Ok(mut guard) = runtime.try_lock() { runtime.check_host_under_owner(&mut guard)?; }
                Err(map_pool_runtime_error(tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen))
            }
            Self::Standalone(_) => Ok(()),
            Self::Mounted(owner) => owner.check_volume_host_live().map_err(map_filesystem_error),
        }
    }

    fn standalone_read_admission(&self, guard: &PoolRuntime)
        -> Option<Arc<tidefs_pool_runtime::StandaloneCheckpointAdmission>>
    {
        matches!(self, Self::Standalone(_)).then(|| guard.standalone_checkpoint_admission())
    }

    // Neither carrier holds its Pool owner across a provider wait. Every
    // rejoin, including the second pin, takes the original admission path.
    fn with_volume_input<T>(&self, private: bool, until: Instant,
        use_owner: impl FnOnce(&PoolRuntime) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        // Retry admission only. The caller owns the same export, detached
        // response and pin throughout. Run the consuming callback once.
        match self {
            Self::Standalone(runtime) => {
                let guard = wait_volume_admission(until, || {
                    match runtime.try_lock() {
                        Ok(mut guard) => {
                            runtime.check_host_under_owner(&mut guard)?;
                            Ok((!guard.standalone_checkpoint_closed() && guard.volume_staging_route(false).is_ready()).then_some(guard))
                        }
                        Err(std::sync::TryLockError::WouldBlock) => { self.check_volume_host_live()?; Ok(None) }
                        Err(std::sync::TryLockError::Poisoned(_)) => Err(poisoned_pool_owner()),
                    }
                })?;
                use_owner(&guard)
            }
            Self::Mounted(owner) => {
                let (guard, _) = mounted_volume_owner(owner, "prepare volume write", true, private, until)?;
                use_owner(guard.pool_runtime())
            }
        }
    }
}

#[derive(Debug)]
struct ClusteredPoolVolumeAuthority {
    lease: PoolLeaseToken,
    deadline: ExternalMutationDeadline,
    session: Option<Box<dyn ClusterLeaseSession>>,
    next_renewal: Option<Instant>,
    released: bool,
}

/// Real named-volume backend over the canonical Pool runtime.
///
/// Standalone exports own the runtime directly. A mounted export shares the
/// already-open filesystem/Pool owner and locks it only for one backend call;
/// the ublk service loop never holds the FUSE engine mutex for its lifetime.
pub struct PoolVolumeBackend {
    owner: PoolVolumeOwner,
    volume: Option<PoolVolume>,
    flush_reply: Arc<VolumeFlushReply>,
    writeback_error: Option<BackendError>,
    geometry: BlockDeviceGeometry,
    read_only: bool,
    clustered_authority: Option<ClusteredPoolVolumeAuthority>,
    #[cfg(all(test, target_os = "linux", feature = "ublk-host"))]
    pack_test_requests: Option<pack_ublk_test::Requests>,
    #[cfg(target_os = "linux")]
    named_pack_requests: Option<live_named_pack::NamedPackRequests>,
}

impl PoolVolumeBackend {
    /// Canonical identity of the attached named volume, not its pathname.
    pub fn dataset_id(&self) -> [u8; 16] {
        *self.volume().dataset_id().as_bytes()
    }

    pub fn open_standalone(
        runtime: tidefs_pool_runtime::PoolRuntime,
        path: &str,
        read_only: bool,
    ) -> Result<Self, BackendError> {
        Self::open_shared(
            Arc::new(StandalonePoolRuntime::new(runtime)),
            path,
            read_only,
        )
    }

    /// Open a named Pool volume under one authenticated clustered writer
    /// lease. The caller derives `valid_until` immediately from the remaining
    /// lifetime reported with the committed grant, so later validation and
    /// Pool reopen work cannot restart that already-elapsing window.
    pub fn open_clustered(
        runtime: tidefs_pool_runtime::PoolRuntime,
        path: &str,
        read_only: bool,
        lease: PoolLeaseToken,
        valid_until: Instant,
    ) -> Result<Self, BackendError> {
        Self::open_clustered_shared(
            Arc::new(StandalonePoolRuntime::new(runtime)),
            path,
            read_only,
            lease,
            valid_until,
        )
    }

    pub fn open_clustered_shared(
        runtime: SharedPoolRuntime,
        path: &str,
        read_only: bool,
        lease: PoolLeaseToken,
        valid_until: Instant,
    ) -> Result<Self, BackendError> {
        let deadline = ExternalMutationDeadline::new_until(valid_until);
        let volume = {
            let mut runtime = lock_pool_runtime(&runtime)?;
            validate_clustered_lease(&runtime, &lease, valid_until)?;
            let volume = runtime
                .open_volume_export(path)
                .map_err(map_pool_runtime_error)?;
            runtime
                .install_external_mutation_deadline(deadline.clone())
                .map_err(map_pool_runtime_error)?;
            volume
        };
        let mut backend =
            Self::from_open_volume(PoolVolumeOwner::Standalone(runtime), volume, read_only)?;
        backend.clustered_authority = Some(ClusteredPoolVolumeAuthority {
            lease,
            deadline,
            session: None,
            next_renewal: None,
            released: false,
        });
        Ok(backend)
    }

    /// Open the real clustered carrier with the live session required to
    /// renew and release its authenticated Pool lease.
    pub fn open_renewable_clustered(
        runtime: tidefs_pool_runtime::PoolRuntime,
        path: &str,
        read_only: bool,
        grant: ClusterLeaseGrant,
        session: Box<dyn ClusterLeaseSession>,
    ) -> Result<Self, BackendError> {
        Self::open_renewable_clustered_shared(
            Arc::new(StandalonePoolRuntime::new(runtime)),
            path,
            read_only,
            grant,
            session,
        )
    }

    pub fn open_renewable_clustered_shared(
        runtime: SharedPoolRuntime,
        path: &str,
        read_only: bool,
        grant: ClusterLeaseGrant,
        mut session: Box<dyn ClusterLeaseSession>,
    ) -> Result<Self, BackendError> {
        let token = grant.token.clone();
        let valid_until = grant.valid_until;
        let opened =
            Self::open_clustered_shared(runtime, path, read_only, token.clone(), valid_until);
        let mut backend = match opened {
            Ok(backend) => backend,
            Err(error) => {
                return Err(match session.release(&token) {
                    Ok(()) => error,
                    Err(release_error) => BackendError::Other(format!(
                        "{error}; additionally failed to release rejected clustered Pool lease: {release_error}"
                    )),
                });
            }
        };
        let authority = backend
            .clustered_authority
            .as_mut()
            .expect("open_clustered installed clustered authority");
        authority.next_renewal = Some(cluster_lease_renewal_at(valid_until));
        authority.session = Some(session);
        Ok(backend)
    }

    /// Open a named volume through a shared neutral Pool owner.
    ///
    /// The ublk data path locks this owner only for one backend operation, so
    /// the same runtime can serialize live-owner administration without a
    /// second Pool open or authority path.
    pub fn open_shared(
        runtime: SharedPoolRuntime,
        path: &str,
        read_only: bool,
    ) -> Result<Self, BackendError> {
        let volume = lock_pool_runtime(&runtime)?
            .open_volume_export(path)
            .map_err(map_pool_runtime_error)?;
        let read_only = read_only || volume.export_read_only();
        Self::from_open_volume(PoolVolumeOwner::Standalone(runtime), volume, read_only)
    }

    fn from_open_volume(
        owner: PoolVolumeOwner,
        volume: tidefs_pool_runtime::PoolVolume,
        read_only: bool,
    ) -> Result<Self, BackendError> {
        let geometry = BlockDeviceGeometry::from_pool(volume.geometry())?;
        Ok(Self {
            owner,
            volume: Some(volume),
            flush_reply: Arc::default(),
            writeback_error: None,
            geometry,
            read_only,
            clustered_authority: None,
            #[cfg(all(test, target_os = "linux", feature = "ublk-host"))]
            pack_test_requests: None,
            #[cfg(target_os = "linux")]
            named_pack_requests: None,
        })
    }

    pub fn open_mounted(
        owner: tidefs_local_filesystem::SharedPoolDatasetOwner,
        path: &str,
        read_only: bool,
    ) -> Result<Self, BackendError> {
        let volume = owner
            .borrow()
            .pool_runtime()
            .open_volume_export(path)
            .map_err(map_pool_runtime_error)?;
        let read_only = read_only || volume.export_read_only();
        Self::from_open_volume(PoolVolumeOwner::Mounted(owner), volume, read_only)
    }

    fn volume(&self) -> &PoolVolume {
        self.volume
            .as_ref()
            .expect("this backend owns its export outside FLUSH")
    }

    /// Renew the process-local gate only with the same committed writer,
    /// lease, epoch, and fence. Ownership transfer requires a full Pool reopen
    /// so a stale backend can never be retargeted to a successor lease.
    pub fn renew_clustered_authority(
        &mut self,
        lease: PoolLeaseToken,
        valid_until: Instant,
    ) -> Result<(), BackendError> {
        let authority =
            self.clustered_authority
                .as_mut()
                .ok_or(BackendError::InvalidClusterAuthority(
                    "backend is not a clustered export",
                ))?;
        if !authority.deadline.is_live() {
            return Err(BackendError::ClusterAuthorityExpired);
        }
        if !lease.is_valid()
            || lease.pool_guid != authority.lease.pool_guid
            || lease.node_id != authority.lease.node_id
            || lease.epoch != authority.lease.epoch
            || lease.lease_id != authority.lease.lease_id
            || lease.slot != authority.lease.slot
            || lease.write_fence != authority.lease.write_fence
            || lease.expiration_deadline_ms <= authority.lease.expiration_deadline_ms
        {
            return Err(BackendError::InvalidClusterAuthority(
                "renewal does not extend the same writer lease and fence",
            ));
        }
        if authority
            .deadline
            .valid_until()
            .is_none_or(|current| valid_until <= current)
        {
            return Err(BackendError::InvalidClusterAuthority(
                "renewal does not advance the process-local deadline",
            ));
        }
        if !authority.deadline.renew_until(valid_until) {
            return Err(BackendError::ClusterAuthorityExpired);
        }
        if authority.session.is_some() {
            authority.next_renewal = Some(cluster_lease_renewal_at(valid_until));
        }
        authority.lease = lease;
        Ok(())
    }

    /// Renew the live carrier authority when due. Every failure first fences
    /// the backend, so the caller can safely tear down ublk without admitting
    /// another Pool operation.
    pub fn maintain_clustered_authority(&mut self) -> Result<(), BackendError> {
        let Some(authority) = self.clustered_authority.as_mut() else {
            return Ok(());
        };
        if authority.released || !authority.deadline.is_live() {
            authority.deadline.fence();
            return Err(BackendError::ClusterAuthorityExpired);
        }
        let next_renewal = match authority.next_renewal {
            Some(next_renewal) => next_renewal,
            None => {
                authority.deadline.fence();
                return Err(BackendError::InvalidClusterAuthority(
                    "live carrier has no renewal schedule",
                ));
            }
        };
        if Instant::now() < next_renewal {
            return Ok(());
        }
        let token = authority.lease.clone();
        let Some(session) = authority.session.as_mut() else {
            authority.deadline.fence();
            return Err(BackendError::InvalidClusterAuthority(
                "live carrier has no renewal session",
            ));
        };
        let renewed = match session.renew(&token) {
            Ok(renewed) => renewed,
            Err(error) => {
                authority.deadline.fence();
                return Err(BackendError::Other(format!(
                    "clustered Pool lease renewal failed: {error}"
                )));
            }
        };
        if let Err(error) = self.renew_clustered_authority(renewed.token, renewed.valid_until) {
            self.fence_clustered_authority()?;
            return Err(error);
        }
        Ok(())
    }

    /// Fence first, then release the retained lease after the ublk device has
    /// stopped and can no longer issue Pool I/O.
    pub fn release_clustered_authority(&mut self) -> Result<(), BackendError> {
        let authority =
            self.clustered_authority
                .as_mut()
                .ok_or(BackendError::InvalidClusterAuthority(
                    "backend is not a clustered export",
                ))?;
        if authority.released {
            return Ok(());
        }
        authority.deadline.fence();
        let session = authority
            .session
            .as_mut()
            .ok_or(BackendError::InvalidClusterAuthority(
                "clustered export has no live release session",
            ))?;
        session.release(&authority.lease).map_err(|error| {
            BackendError::Other(format!("release clustered Pool lease: {error}"))
        })?;
        authority.released = true;
        Ok(())
    }

    /// Quarantine this backend immediately after release or authority loss.
    pub fn fence_clustered_authority(&self) -> Result<(), BackendError> {
        let authority =
            self.clustered_authority
                .as_ref()
                .ok_or(BackendError::InvalidClusterAuthority(
                    "backend is not a clustered export",
                ))?;
        authority.deadline.fence();
        Ok(())
    }

    fn ensure_clustered_authority(&self) -> Result<(), BackendError> {
        if self
            .clustered_authority
            .as_ref()
            .is_some_and(|authority| !authority.deadline.is_live())
        {
            Err(BackendError::ClusterAuthorityExpired)
        } else {
            Ok(())
        }
    }

    // A new edit can publish older requests. Never retry a failed idle
    // writeback until FLUSH or final drain reports the original error.
    fn ensure_edit_allowed(&self) -> Result<(), BackendError> {
        if self.read_only {
            return Err(BackendError::ReadOnly);
        }
        match &self.writeback_error {
            None => Ok(()),
            Some(BackendError::NoSpace) => Err(BackendError::NoSpace),
            Some(BackendError::Io(e)) => Err(BackendError::Io(std::io::Error::from_raw_os_error(
                e.raw_os_error().unwrap_or(libc::EIO),
            ))),
            Some(_) => Err(BackendError::BackingStoreUnavailable),
        }
    }

    fn zero_blocks(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
        preserve_mappings: bool,
    ) -> Result<(), BackendError> {
        self.ensure_clustered_authority()?;
        #[cfg(target_os = "linux")]
        if let PoolVolumeOwner::Standalone(runtime) = &self.owner { runtime.ensure_host_live()?; }
        self.ensure_edit_allowed()?;
        if block_size_bytes != self.geometry.block_size_bytes {
            return Err(BackendError::MisalignedRange);
        }
        let start_block = u64::try_from(start_block).map_err(|_| BackendError::OutOfBounds)?;
        let block_count = u64::try_from(block_count).map_err(|_| BackendError::OutOfBounds)?;
        match (&self.owner, self.volume.as_mut().expect("live export")) {
            (PoolVolumeOwner::Standalone(runtime), volume)
                if self.clustered_authority.is_some() =>
            {
                let mut zero = plan_zero(volume, start_block, block_count, preserve_mappings);
                admit_standalone_volume_edit(runtime, |runtime| zero.stage_under_owner(runtime))
            }
            (PoolVolumeOwner::Standalone(runtime), volume) => {
                let zero = volume.plan_bounded_local_zero(start_block, block_count, preserve_mappings);
                apply_standalone_volume_edit(runtime, zero)
            }
            (PoolVolumeOwner::Mounted(owner), volume) => {
                let local = self.clustered_authority.is_none();
                let zero = if local {
                    volume.plan_bounded_local_zero(start_block, block_count, preserve_mappings)
                } else {
                    plan_zero(volume, start_block, block_count, preserve_mappings)
                };
                apply_mounted_volume_edit(owner, zero, local, "zero Pool volume blocks", Instant::now() + Duration::from_secs(1))
            }
        }
    }
}

impl BlockVolumeStorageBackend for PoolVolumeBackend {
    fn service_writeback(&mut self, idle: bool) {
        let PoolVolumeOwner::Mounted(owner) = &self.owner else { return };
        if self.read_only || self.clustered_authority.is_some() || self.writeback_error.is_some() {
            return;
        }
        let volume = self.volume.as_mut().expect("live export");
        self.writeback_error = owner.writeback_mounted_volume_if_due(volume, idle).err().map(map_filesystem_error);
    }

    #[cfg(target_os = "linux")]
    fn serve_named_pack_request(&mut self, device: u32) {
        self.service_named_pack_request(device);
    }
    fn accepts_whole_pool_requests(&self) -> bool {
        self.clustered_authority.is_none()
    }

    fn maintain_writer_authority(&mut self) -> Result<(), BackendError> {
        self.maintain_clustered_authority()?;
        #[cfg(target_os = "linux")]
        if let PoolVolumeOwner::Standalone(runtime) = &self.owner { runtime.ensure_host_live()?; }
        #[cfg(all(test, target_os = "linux", feature = "ublk-host"))]
        pack_ublk_test::step(self);
        Ok(())
    }

    fn read_blocks(
        &self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<BackendReadResult, BackendError> {
        self.ensure_clustered_authority()?;
        if block_size_bytes != self.geometry.block_size_bytes {
            return Err(BackendError::MisalignedRange);
        }
        let start_block = u64::try_from(start_block).map_err(|_| BackendError::OutOfBounds)?;
        let block_count = u64::try_from(block_count).map_err(|_| BackendError::OutOfBounds)?;
        use tidefs_pool_runtime::LocalExportBlockRead;
        let volume = self.volume();
        #[cfg(target_os = "linux")]
        self.owner.ensure_host_live()?;
        if self.clustered_authority.is_none() {
            #[cfg(target_os = "linux")]
            if let Some(host) = self.owner.host_io() {
                let (bytes, delivery) = hosted_volume_read(&self.owner, host, volume, start_block, block_count)?;
                return Ok(BackendReadResult {
                    completion_class: BlockVolumeCompletionClass::Completed,
                    payload: Some(BackendReadPayload { bytes, _delivery: delivery }),
                });
            }
            if let Some(payload) = private_volume_read(&self.owner, volume, start_block, block_count)? {
                return Ok(BackendReadResult {
                    completion_class: BlockVolumeCompletionClass::Completed,
                    payload: Some(payload.into()),
                });
            }
        }
        let payload = match &self.owner {
            PoolVolumeOwner::Standalone(runtime) => 'local: {
                let mut guard = lock_standalone_media(runtime)?;
                let admission = guard.standalone_checkpoint_admission();
                let mut deferred_pair_failed = false;
                if self.clustered_authority.is_none() {
                    if let Some(map) =
                        volume.prepare_volume_map_read(&guard, start_block, block_count, true).map_err(map_pool_runtime_error)?
                    {
                        drop(guard);
                        let map = map.read_with_release(|| admission.read_stage_finished());
                        // Decide under the same owner that closes admission.
                        // A terminal hole needs no new pin even if the turn
                        // closed after the map read finished.
                        guard = loop {
                            let owner = lock_pool_runtime(runtime)?;
                            if !admission.closed() {
                                break owner;
                            }
                            let hole_len = map.as_ref().and_then(|map| map.current_hole_len(&owner));
                            drop(owner);
                            if let Some(len) = hole_len {
                                break 'local vec![0; len];
                            }
                            admission.wait_open();
                        };
                        if let Some(map) = map {
                            if let Some(read) = map.finish(&guard, true).map_err(map_pool_runtime_error)? {
                                match read {
                                    LocalExportBlockRead::Complete(payload) => break 'local payload,
                                    LocalExportBlockRead::Detached(plan) => {
                                        let deferred = plan.defers_range_receipt();
                                        drop(guard);
                                        let read = plan.read_with_release(|| admission.read_stage_finished());
                                        if let Some(payload) = read.map_err(map_pool_runtime_error)? {
                                            break 'local payload;
                                        }
                                        guard = lock_standalone_media(runtime)?;
                                        deferred_pair_failed = deferred;
                                    }
                                }
                            }
                        }
                    }
                    if block_count == 1 {
                        let read = volume
                            .prepare_local_export_block_read(&guard, start_block)
                            .map_err(map_pool_runtime_error)?;
                        break 'local match read {
                            LocalExportBlockRead::Complete(payload) => payload,
                            LocalExportBlockRead::Detached(plan) => {
                                drop(guard);
                                let read = plan.read_with_release(|| admission.read_stage_finished());
                                if let Some(payload) = read.map_err(map_pool_runtime_error)? {
                                    payload
                                } else {
                                    guard = lock_standalone_media(runtime)?;
                                    volume
                                        .retry_local_export_block_read(&guard, start_block)
                                        .map_err(map_pool_runtime_error)?
                                }
                            }
                        };
                    }
                }
                let plan = if self.clustered_authority.is_none() && block_count > 1 {
                    if deferred_pair_failed {
                        volume.prepare_local_export_read(&guard, start_block, block_count)
                    } else {
                        volume.prepare_standalone_export_range(&guard, start_block, block_count)
                    }
                } else {
                    Ok(None)
                };
                if let Some(plan) = plan.map_err(map_pool_runtime_error)? {
                    let deferred = plan.defers_range_receipt();
                    drop(guard);
                    let read = plan.read_with_release(|| admission.read_stage_finished());
                    if let Some(payload) = read.map_err(map_pool_runtime_error)? {
                        payload
                    } else {
                        let guard = lock_standalone_media(runtime)?;
                        // Re-run the same guarded selection on speculative
                        // refusal; an observed plan already did that work.
                        let retry = if deferred {
                            volume.prepare_local_export_read(&guard, start_block, block_count)
                                .map_err(map_pool_runtime_error)?
                                .map(|plan| plan.read()).transpose().map_err(map_pool_runtime_error)?.flatten()
                        } else {
                            None
                        };
                        match retry {
                            Some(payload) => payload,
                            None => volume
                                .read_blocks(&guard, start_block, block_count)
                                .map_err(map_pool_runtime_error)?,
                        }
                    }
                } else {
                    volume
                        .read_blocks(&guard, start_block, block_count)
                        .map_err(map_pool_runtime_error)?
                }
            }
            PoolVolumeOwner::Mounted(owner) => 'mounted: {
                use tidefs_pool_runtime::MountedVolumeRead;
                let mut guard = match volume.read_mounted_repeat(
                    start_block, block_count, || owner.try_borrow_mut(), || owner.borrow(),
                ) {
                    MountedVolumeRead::Complete(payload) => break 'mounted payload,
                    MountedVolumeRead::Guarded => break 'mounted volume
                        .read_blocks(owner.borrow().pool_runtime(), start_block, block_count)
                        .map_err(map_pool_runtime_error)?,
                    MountedVolumeRead::Miss(guard) => guard,
                };
                if let Some(map) = volume.prepare_volume_map_read(
                    guard.pool_runtime(), start_block, block_count, false,
                ).map_err(map_pool_runtime_error)? {
                    drop(guard);
                    let map = map.read();
                    guard = owner.borrow();
                    if let Some(map) = map {
                        if let Some(read) = map.finish(guard.pool_runtime(), false).map_err(map_pool_runtime_error)? {
                            match read {
                                LocalExportBlockRead::Complete(payload) => break 'mounted payload,
                                LocalExportBlockRead::Detached(plan) => {
                                    drop(guard);
                                    if let Some(payload) = plan.read().map_err(map_pool_runtime_error)? {
                                        break 'mounted payload;
                                    }
                                    guard = owner.borrow();
                                }
                            }
                        }
                    }
                }
                let plan = volume.prepare_local_export_read(
                    guard.pool_runtime(), start_block, block_count,
                );
                if let Some(plan) = plan.map_err(map_pool_runtime_error)? {
                    drop(guard);
                    if let Some(payload) = plan.read().map_err(map_pool_runtime_error)? {
                        payload
                    } else {
                        // Keep the ordinary predecessor and transform fallback.
                        volume
                            .read_blocks(owner.borrow().pool_runtime(), start_block, block_count)
                            .map_err(map_pool_runtime_error)?
                    }
                } else {
                    volume
                        .read_blocks(guard.pool_runtime(), start_block, block_count)
                        .map_err(map_pool_runtime_error)?
                }
            }
        };
        Ok(BackendReadResult {
            completion_class: BlockVolumeCompletionClass::Completed,
            payload: Some(payload.into()),
        })
    }

    fn write_blocks(
        &mut self,
        start_block: usize,
        payload: &[u8],
        block_size_bytes: usize,
    ) -> Result<BackendWriteResult, BackendError> {
        self.ensure_clustered_authority()?;
        self.ensure_edit_allowed()?;
        if block_size_bytes != self.geometry.block_size_bytes
            || payload.len() % block_size_bytes != 0
        {
            return Err(BackendError::MisalignedRange);
        }
        let start_block = u64::try_from(start_block).map_err(|_| BackendError::OutOfBounds)?;
        let until = Instant::now() + Duration::from_secs(1);
        #[cfg(target_os = "linux")]
        let image = if self.clustered_authority.is_none() && !payload.is_empty() {
            match self.owner.host_io() {
                Some(host) => hosted_volume_write(&self.owner, host, self.volume(), start_block, payload, until)?,
                None => None,
            }
        } else { None };
        #[cfg(target_os = "linux")]
        let payload = image.as_deref().unwrap_or(payload);
        match (&self.owner, self.volume.as_mut().expect("live export")) {
            (PoolVolumeOwner::Standalone(runtime), volume)
                if self.clustered_authority.is_some() =>
            {
                admit_standalone_volume_edit(runtime, |runtime| {
                    volume.write_blocks(runtime, start_block, payload)
                })?;
            }
            (PoolVolumeOwner::Standalone(runtime), volume) => {
                let write = tidefs_pool_runtime::ClassifiedVolumeWrite::classify_bounded_local(payload);
                let edit = volume.plan_local_write(start_block, write);
                apply_standalone_volume_edit(runtime, edit)?;
            }
            (PoolVolumeOwner::Mounted(owner), volume) => {
                use tidefs_pool_runtime::ClassifiedVolumeWrite;
                let local = self.clustered_authority.is_none();
                let write = if local {
                    ClassifiedVolumeWrite::classify_bounded_local(payload)
                } else {
                    ClassifiedVolumeWrite::classify(payload)
                };
                let write = volume.plan_local_write(start_block, write);
                apply_mounted_volume_edit(owner, write, local, "write Pool volume blocks", until)?;
            }
        }
        Ok(BackendWriteResult {
            completion_class: BlockVolumeCompletionClass::Completed,
        })
    }

    fn flush(&mut self) -> Result<Option<u64>, BackendError> {
        let until = Instant::now() + Duration::from_secs(30);
        self.ensure_clustered_authority()?;
        #[cfg(target_os = "linux")]
        if let PoolVolumeOwner::Standalone(runtime) = &self.owner {
            if runtime.host.get().is_some_and(|host| host.lost()) {
                if let Ok(mut owner) = runtime.try_lock() { runtime.check_host_under_owner(&mut owner)?; }
                return Err(map_pool_runtime_error(tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen));
            }
        }
        if self.read_only {
            return Err(BackendError::ReadOnly);
        }
        if let Some(error) = self.writeback_error.take() {
            return Err(error);
        }
        match &self.owner {
            PoolVolumeOwner::Standalone(runtime) if self.clustered_authority.is_some() => {
                let mut guard = lock_pool_runtime(runtime)?;
                self.volume
                    .as_mut()
                    .expect("live export")
                    .flush(&mut guard)
                    .map_err(map_pool_runtime_error)
            }
            PoolVolumeOwner::Standalone(runtime) => {
                flush_ready_volume(runtime, &mut self.volume, &self.flush_reply, until)
            }
            PoolVolumeOwner::Mounted(owner) => owner
                .flush_mounted_volume(self.volume.as_mut().expect("live export"))
                .map_err(map_filesystem_error),
        }
        .map(|()| None)
    }

    fn discard_blocks(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError> {
        self.zero_blocks(start_block, block_count, block_size_bytes, false)
    }

    fn write_zeroes(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError> {
        self.zero_blocks(start_block, block_count, block_size_bytes, false)
    }

    fn write_zeroes_no_unmap(
        &mut self,
        start_block: usize,
        block_count: usize,
        block_size_bytes: usize,
    ) -> Result<(), BackendError> {
        self.zero_blocks(start_block, block_count, block_size_bytes, true)
    }

    fn geometry(&self) -> BlockDeviceGeometry {
        self.geometry
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }
}

fn plan_zero(
    volume: &mut PoolVolume,
    start: u64,
    count: u64,
    preserve_mappings: bool,
) -> tidefs_pool_runtime::PlannedLocalVolumeEdit<'_, 'static> {
    if preserve_mappings {
        volume.plan_local_zero_mapped(start, count)
    } else {
        volume.plan_local_zero(start, count)
    }
}

fn apply_standalone_volume_edit(
    runtime: &SharedPoolRuntime,
    edit: tidefs_pool_runtime::PlannedLocalVolumeEdit<'_, '_>,
) -> Result<(), BackendError> {
    let mut guard = standalone_edit_owner(runtime, true)?;
    use tidefs_pool_runtime::LocalVolumeLeafAdmission;
    let mut edit = match edit
        .pin_fresh_leaves(&guard)
        .map_err(map_pool_runtime_error)?
    {
        LocalVolumeLeafAdmission::Guarded(edit) => edit,
        LocalVolumeLeafAdmission::Pinned(pinned) => {
            let admission = guard.standalone_checkpoint_admission();
            drop(guard);
            let read = pinned.read_with_release(|| admission.read_stage_finished());
            // Only the live owner may validate the observed births.
            guard = lock_standalone_media(runtime)?;
            read.finish(&guard).map_err(map_pool_runtime_error)?
        }
    };
    admit_with_checkpoint_turn(runtime, guard, |guard| {
        let (mut owner, refusal) = match edit.stage_releasing_owner(guard, |guard| guard) {
            Err((owner, refusal @ tidefs_pool_runtime::PoolRuntimeError::PhysicalNoSpace { .. })) => (owner, refusal),
            result => return result,
        };
        match edit.make_volume_discard_room(&mut owner) {
            Ok(true) => edit.stage_releasing_owner(owner, |guard| guard),
            Ok(false) => Err((owner, refusal)),
            Err(error) => Err((owner, error)),
        }
    })
}

fn standalone_edit_owner(
    runtime: &SharedPoolRuntime,
    retry_transfer: bool,
) -> Result<MutexGuard<'_, PoolRuntime>, BackendError> {
    let mut guard = lock_standalone_media(runtime)?;
    if let Err(error) = guard.checkpoint_standalone_raw_retirement() {
        if !retry_transfer || !guard.raw_retirement_retryable(&error) {
            return Err(map_pool_runtime_error(error));
        }
        // No edit or append claim exists yet. Plan again under the same owner.
        guard.checkpoint_standalone_raw_retirement().map_err(map_pool_runtime_error)?;
    }
    Ok(guard)
}

fn admit_standalone_volume_edit(
    runtime: &SharedPoolRuntime,
    mut admit: impl FnMut(&PoolRuntime) -> tidefs_pool_runtime::Result<()>,
) -> Result<(), BackendError> {
    admit_with_checkpoint_turn(runtime, standalone_edit_owner(runtime, false)?, |guard| {
        admit(&guard).map_err(|error| (guard, error))
    })
}

// Both paths reserve all required space before staging any edit. No
// speculative read or reservation survives into a retry after retirement.
fn admit_with_checkpoint_turn<'a>(
    runtime: &'a SharedPoolRuntime,
    mut guard: MutexGuard<'a, PoolRuntime>,
    mut admit: impl FnMut(MutexGuard<'a, PoolRuntime>)
        -> Result<(), (MutexGuard<'a, PoolRuntime>, tidefs_pool_runtime::PoolRuntimeError)>,
) -> Result<(), BackendError> {
    let error = match admit(guard) {
        Err((held, error @ tidefs_pool_runtime::PoolRuntimeError::PhysicalNoSpace { .. }))
            if held.standalone_checkpoint_turn_needed() =>
        {
            guard = held;
            error
        }
        result => return result.map_err(|(_, error)| map_pool_runtime_error(error)),
    };
    let admission = guard.standalone_checkpoint_admission();
    let turn = admission
        .reserve()
        .expect("open standalone admission under the owner");
    let end = Instant::now() + Duration::from_secs(1);
    loop {
        if Instant::now() >= end {
            return Err(map_pool_runtime_error(error));
        }
        let event = turn.event();
        if !guard.standalone_checkpoint_pins_active() {
            if let Err(failure) = guard.finish_standalone_checkpoint_turn(&turn) {
                if Instant::now() >= end || !guard.raw_retirement_retryable(&failure) {
                    return Err(map_pool_runtime_error(failure));
                }
                // No edit was staged. Replan once with the same owner and
                // reservation; never reuse an incomplete attempt's witnesses.
                guard.finish_standalone_checkpoint_turn(&turn).map_err(map_pool_runtime_error)?;
            }
            // The inventory is settled, but the edit is still unstaged.
            if Instant::now() >= end {
                return Err(map_pool_runtime_error(error));
            }
            // Reopen admission while still holding the owner; a successful
            // retry can then release it before the private copy.
            drop(turn);
            return admit(guard).map_err(|(_, error)| map_pool_runtime_error(error));
        }
        let Some(remaining) = end.checked_duration_since(Instant::now()) else {
            return Err(map_pool_runtime_error(error));
        };
        drop(guard);
        turn.wait(event, remaining);
        // A pin wakeup does not make the owner free. Bound this rare
        // reacquisition without adding work to ordinary owner unlocks.
        guard = loop {
            let Some(remaining) = end.checked_duration_since(Instant::now()) else {
                return Err(map_pool_runtime_error(error));
            };
            match runtime.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::Poisoned(_)) => return Err(poisoned_pool_owner()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(remaining.min(Duration::from_millis(1))),
            }
        };
    }
}

fn volume_flush_refused() -> BackendError {
    BackendError::Io(std::io::Error::from_raw_os_error(libc::EAGAIN))
}

fn lock_volume_flush_owner(runtime: &SharedPoolRuntime, until: Instant) -> Result<MutexGuard<'_, PoolRuntime>, BackendError> {
    loop {
        if Instant::now() >= until { return Err(volume_flush_refused()); }
        match runtime.try_lock() {
            Ok(guard) => {
                #[cfg(target_os = "linux")]
                let guard = {
                    let mut guard = guard;
                    runtime.check_host_under_owner(&mut guard)?;
                    guard
                };
                return Ok(guard);
            }
            Err(TryLockError::Poisoned(_)) => return Err(poisoned_pool_owner()),
            Err(TryLockError::WouldBlock) => wait_volume_flush_gate(runtime, until)?,
        }
    }
}

fn wait_volume_flush_gate(runtime: &SharedPoolRuntime, until: Instant) -> Result<(), BackendError> {
    if Instant::now() >= until { return Err(volume_flush_refused()); }
    #[cfg(target_os = "linux")]
    if let Some(host) = runtime.host.get() {
        return host.wait_volume_event(None, until).map_err(|error| {
            if host.lost() { map_pool_runtime_error(tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen) }
            else if error.kind() == std::io::ErrorKind::TimedOut { volume_flush_refused() }
            else { BackendError::Io(error) }
        });
    }
    let _ = runtime;
    std::thread::sleep(until.saturating_duration_since(Instant::now()).min(Duration::from_millis(1)));
    Ok(())
}

fn guarded_standalone_flush<'owner>(runtime: &'owner SharedPoolRuntime, volume: &mut PoolVolume,
    mut owner: MutexGuard<'owner, PoolRuntime>, until: Instant) -> Result<(), BackendError>
{
    loop {
        if Instant::now() >= until { return Err(volume_flush_refused()); }
        #[cfg(target_os = "linux")]
        let _cut = match owner.guarded_volume_turn(runtime.host.get()) {
            Ok(cut) => cut,
            Err(error) if error.is_volume_selector_busy() => {
                drop(owner);
                wait_volume_flush_gate(runtime, until)?;
                owner = lock_volume_flush_owner(runtime, until)?;
                continue;
            }
            Err(error) => return Err(map_pool_runtime_error(error)),
        };
        return volume.flush_standalone(&mut owner).map_err(map_pool_runtime_error);
    }
}

fn within_standalone_pair_cut<T>(runtime: &SharedPoolRuntime, owner: &mut PoolRuntime,
    until: Instant, select: impl FnOnce(&mut PoolRuntime) -> tidefs_pool_runtime::Result<T>)
    -> tidefs_pool_runtime::Result<Option<T>>
{
    if Instant::now() >= until { return Ok(None); }
    #[cfg(target_os = "linux")]
    let _cut = match owner.guarded_volume_turn(runtime.host.get()) {
        Ok(cut) => cut,
        Err(error) if error.is_volume_selector_busy() => return Ok(None),
        Err(error) => return Err(error),
    };
    let _ = runtime;
    select(owner).map(Some)
}

// A clean gate refusal returns the original pack; a posted continuation
// owns it through every barrier. Neither can restart the callback budget.
fn publish_standalone_pack<'owner>(
    runtime: &'owner SharedPoolRuntime,
    prepared: tidefs_pool_runtime::PreparedLocalVolumeFlush<'_>,
    mut guard: MutexGuard<'owner, PoolRuntime>,
    until: Instant,
) -> Result<(), BackendError> {
    if Instant::now() >= until { return Err(volume_flush_refused()); }
    #[cfg(target_os = "linux")]
    if let Some(host) = runtime.host.get() {
        use tidefs_pool_runtime::HostVolumeTurn;
        let mut prepared = prepared;
        loop {
            runtime.check_host_under_owner(&mut guard)?;
            match prepared.post_standalone_volume_install_until(&mut guard, host, until).map_err(map_pool_runtime_error)? {
                HostVolumeTurn::Complete => return Ok(()),
                HostVolumeTurn::Deferred(original) => {
                    prepared = original;
                    drop(guard);
                    wait_volume_flush_gate(runtime, until)?;
                    guard = lock_volume_flush_owner(runtime, until)?;
                }
                HostVolumeTurn::Posted(job) => {
                    drop(guard);
                    return finish_standalone_install(runtime, job, until);
                }
            }
        }
    }
    prepared.flush_standalone(&mut guard).map_err(map_pool_runtime_error)
}

#[cfg(target_os = "linux")]
fn finish_standalone_install(runtime: &SharedPoolRuntime,
    pending: tidefs_pool_runtime::PendingVolumeInstall<'_>, deadline: Instant) -> Result<(), BackendError>
{
    use tidefs_pool_runtime::VolumeCollectStep;
    pending.drive_until(deadline, map_pool_runtime_error, |flight| {
        let mut owner = match runtime.try_lock() {
            Ok(owner) => owner,
            Err(TryLockError::WouldBlock) => return Ok(VolumeCollectStep::OwnerBusy),
            Err(TryLockError::Poisoned(_)) => return Err(poisoned_pool_owner()),
        };
        runtime.check_host_under_owner(&mut owner)?;
        Ok(if flight.collect_until(&mut owner, deadline, &mut || {}).map_err(map_pool_runtime_error)? {
            VolumeCollectStep::Complete
        } else { VolumeCollectStep::Pending })
    }, |flight| {
        match runtime.try_lock() {
            Ok(owner) => flight.cancel_with_owner(Some(&owner)),
            Err(TryLockError::WouldBlock) => flight.cancel_at_deadline(),
            Err(TryLockError::Poisoned(_)) => {
                drop(flight);
                tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen
            }
        }
    })
}

fn flush_ready_volume(
    runtime: &SharedPoolRuntime,
    slot: &mut Option<PoolVolume>,
    reply: &Arc<VolumeFlushReply>,
    until: Instant,
) -> Result<(), BackendError> {
    let volume = slot.as_mut().expect("live export");
    if !volume.can_offer_standalone_flush_pair() {
        return flush_unpaired_volume(runtime, volume, until);
    }
    match runtime.try_lock() {
        Ok(guard) => return flush_standalone_volume(runtime, volume, guard, until),
        Err(TryLockError::Poisoned(_)) => return Err(poisoned_pool_owner()),
        Err(TryLockError::WouldBlock) => {}
    }
    let mut ready = runtime.ready.lock().unwrap();
    match &*ready {
        ReadyVolumeFlush::Paired(..) | ReadyVolumeFlush::Publishing | ReadyVolumeFlush::Draining { .. } => {
            drop(ready);
            return flush_unpaired_volume(runtime, volume, until);
        }
        ReadyVolumeFlush::Open => {
            *reply.state.lock().unwrap() = VolumeFlushHandoff::Packing;
            *ready = ReadyVolumeFlush::Paired(Arc::clone(reply));
            drop(ready);
            let packing = FollowerPacking { ready: &runtime.ready, reply };
            let pack = runtime.pack_before_wait;
            let volume = slot.take().expect("live export").park_standalone_flush(pack);
            {
                let mut state = reply.state.lock().unwrap();
                if matches!(*state, VolumeFlushHandoff::Abandoned) {
                    *state = VolumeFlushHandoff::Idle;
                    *slot = Some(volume.into_volume());
                    return Err(poisoned_pool_owner());
                }
                if matches!(*state, VolumeFlushHandoff::Serial) {
                    *state = VolumeFlushHandoff::Idle;
                    drop(state);
                    let prepared = volume.restore_unjoined(slot);
                    let mut guard = lock_volume_flush_owner(runtime, until)?;
                    if let Some(prepared) = prepared {
                        if can_prepare_standalone_flush(runtime, &guard) {
                            let (next, prepared) = verify_standalone_early_map(runtime, prepared, guard, until)?;
                            guard = next;
                            if can_prepare_standalone_flush(runtime, &guard) {
                                return publish_standalone_pack(runtime, prepared, guard, until);
                            }
                        }
                    }
                    return guarded_standalone_flush(runtime, slot.as_mut().expect("returned export"), guard, until);
                }
                *state = VolumeFlushHandoff::Offered(volume, until);
            }
            drop(packing);
            let (parked, result) = reply.take_until(until);
            let prepared = parked.restore(slot);
            if let Some(result) = result {
                return result;
            }
            let guard = lock_volume_flush_owner(runtime, until)?;
            if let Some(prepared) = prepared {
                if can_prepare_standalone_flush(runtime, &guard) {
                    return publish_standalone_pack(runtime, prepared, guard, until);
                }
            }
            return flush_standalone_volume(runtime, slot.as_mut().expect("returned export"), guard, until);
        }
        ReadyVolumeFlush::Idle => *ready = ReadyVolumeFlush::Open,
    }
    drop(ready);
    let leader = ReadyFlushLeader(&runtime.ready);
    let leader_dataset = volume.dataset_id();
    let leader_empty = volume.has_empty_flush_map();
    let early = if runtime.pack_before_wait {
        volume.prepare_local_flush()
    } else {
        None
    };
    let mut guard = lock_volume_flush_owner(runtime, until)?;
    if let Some(mut peer) = leader.take_ready() {
        let pair_deadline = until.min(peer.deadline.expect("a joined follower carries its deadline"));
        let other = peer.volume.as_mut().expect("waiting export");
        let result = if guard.can_protect_coupled_raw_root()
            && !guard.standalone_checkpoint_closed()
            && leader_dataset != other.volume().dataset_id()
            && other.volume().can_offer_standalone_flush_pair()
        {
            // Both exports remain exclusive. Nothing is selected until the
            // live owner checks both predecessors and their combined credit.
            let (early, maps) = match early {
                Some(prepared) => {
                    let maps = prepared.volume().pin_local_flush_map_pair(other.volume(), &guard);
                    (Some(prepared), maps)
                }
                None => (None, volume.pin_local_flush_map_pair(other.volume(), &guard)),
            };
            let needs_detached_map = maps.is_some() || (guard.can_protect_ordinary_root()
                && !(leader_empty && other.volume().has_empty_flush_map()));
            let (left, right) = if !needs_detached_map && early.is_some() && other.is_packed() {
                // No pin was admitted and both private packs are ready.
                (early, other.prepare(None))
            } else {
                let admission = guard.standalone_checkpoint_admission();
                // A declined pin is not a request outcome. Joint selection can
                // still authenticate that predecessor on the guarded path.
                drop(guard);
                let [left, right] = if let Some(maps) = maps {
                    let read = maps.read();
                    admission.read_stage_finished();
                    read
                } else {
                    [None, None]
                };
                let left = match (early, left) {
                    (Some(prepared), Some(read)) => prepared.with_read_map(read).ok(),
                    (Some(prepared), None) => Some(prepared),
                    (None, Some(read)) => read.prepare(volume).ok(),
                    (None, None) => volume.prepare_local_flush(),
                };
                let right = other.prepare(right);
                guard = lock_volume_flush_owner(runtime, until)?;
                (left, right)
            };
            match (left, right) {
                (Some(left), Some(right)) => match within_standalone_pair_cut(runtime, &mut guard, pair_deadline,
                    |owner| left.try_flush_standalone_pair(right, owner)) {
                    Ok(Some(PreparedStandalonePair::Published)) => Ok(true),
                    Ok(Some(PreparedStandalonePair::Declined(Some(left))))
                        if !guard.standalone_checkpoint_closed() && guard.can_protect_coupled_raw_root() =>
                    {
                        drop(leader);
                        peer.complete(None);
                        return publish_standalone_pack(runtime, left, guard, until);
                    }
                    Ok(None) | Ok(Some(PreparedStandalonePair::Declined(_))) => Ok(false),
                    Err(error) => Err(error),
                },
                _ => Ok(false),
            }
        } else {
            drop(early);
            within_standalone_pair_cut(runtime, &mut guard, pair_deadline,
                |owner| volume.try_flush_standalone_pair(other.guarded_volume(), owner))
                .map(|published| published.unwrap_or(false))
        };
        match result {
            Ok(false) => {
                drop(leader);
                peer.complete(None);
                return flush_standalone_volume(runtime, volume, guard, until);
            }
            Ok(true) => {
                peer.complete(Some(Ok(())));
                return Ok(());
            }
            Err(error) => {
                let message = error.to_string();
                peer.complete(Some(Err(BackendError::Io(std::io::Error::other(message)))));
                return Err(map_pool_runtime_error(error));
            }
        }
    }
    let mut leader = Some(leader);
    if let Some(mut prepared) = early {
        if can_prepare_standalone_flush(runtime, &guard) {
            let mut serial = None;
            #[cfg(target_os = "linux")]
            let (next, pin) = if prepared.needs_flush_map() {
                pin_standalone_early_map(runtime, prepared.volume(), guard, true, until)?
            } else { (guard, None) };
            #[cfg(not(target_os = "linux"))]
            let (next, pin) = {
                let pin = prepared.pin_map(&guard).map_err(map_pool_runtime_error)?;
                (guard, pin)
            };
            guard = next;
            if let Some(pinned) = pin {
                if leader.as_ref().is_some_and(ReadyFlushLeader::can_transfer_to_serial) {
                    if let Ok(permit) = runtime.early_serial.try_lock() {
                        serial = Some(permit);
                        drop(leader.take());
                    }
                }
                (guard, prepared) = read_standalone_early_map(runtime, prepared, guard, pinned, until)?;
            }
            if can_prepare_standalone_flush(runtime, &guard) {
                return publish_standalone_pack(runtime, prepared, guard, until);
            }
            drop(serial);
        }
    }
    drop(leader);
    flush_standalone_volume(runtime, volume, guard, until)
}

fn flush_unpaired_volume(runtime: &SharedPoolRuntime, volume: &mut PoolVolume, until: Instant) -> Result<(), BackendError> {
    // Keep the direct pin path for populated singletons. A mirror pack
    // keeps its existing serial permit through any detached map read.
    if runtime.pack_before_wait && volume.can_prepare_local_flush()
        && (runtime.pack_populated_before_wait || !volume.can_capture_local_flush_map())
    {
        match runtime.try_lock() {
            Ok(guard) => return flush_standalone_volume(runtime, volume, guard, until),
            Err(TryLockError::Poisoned(_)) => return Err(poisoned_pool_owner()),
            Err(TryLockError::WouldBlock) => {}
        }
        // A miss must stay guarded even after it obtains the owner.
        // Do not wait for scratch space or touch the ready slot.
        let Ok(_permit) = runtime.early_serial.try_lock() else {
            let guard = lock_volume_flush_owner(runtime, until)?;
            return guarded_standalone_flush(runtime, volume, guard, until);
        };
        if let Some(prepared) = volume.prepare_local_flush() {
            let mut guard = lock_volume_flush_owner(runtime, until)?;
            if can_prepare_standalone_flush(runtime, &guard) {
                let (next, prepared) = verify_standalone_early_map(runtime, prepared, guard, until)?;
                guard = next;
                if can_prepare_standalone_flush(runtime, &guard) {
                    return publish_standalone_pack(runtime, prepared, guard, until);
                }
            }
            // A closed turn or changed roster keeps the guarded path.
            return guarded_standalone_flush(runtime, volume, guard, until);
        }
    }
    flush_standalone_volume(runtime, volume, lock_volume_flush_owner(runtime, until)?, until)
}

fn can_prepare_standalone_flush(runtime: &SharedPoolRuntime, owner: &PoolRuntime) -> bool {
    #[cfg(target_os = "linux")]
    if runtime.host.get().is_some() { return owner.can_protect_coupled_raw_root(); }
    let _ = runtime;
    !owner.standalone_checkpoint_closed() && owner.can_protect_coupled_raw_root()
}

// A ready slot or serial permit still owns any leaf pack across this read.
fn pin_standalone_early_map<'owner>(runtime: &'owner SharedPoolRuntime, volume: &PoolVolume,
    #[allow(unused_mut)] mut guard: MutexGuard<'owner, PoolRuntime>, coupled: bool, until: Instant)
    -> Result<(MutexGuard<'owner, PoolRuntime>, Option<tidefs_pool_runtime::PinnedLocalFlushMap>), BackendError>
{
    #[cfg(target_os = "linux")]
    if let Some(host) = runtime.host.get() {
        loop {
            check_volume_admission_deadline(until)?;
            match volume.pin_hosted_flush_map(&guard, host).map_err(map_pool_runtime_error)? {
                std::task::Poll::Ready(Some(pin)) => return Ok((guard, Some(pin))),
                std::task::Poll::Ready(None) => break,
                std::task::Poll::Pending => {
                    drop(guard);
                    wait_volume_flush_gate(runtime, until)?;
                    guard = lock_volume_flush_owner(runtime, until)?;
                }
            }
        }
        // Unsupported hosted shapes keep their guarded publication path.
        return Ok((guard, None));
    }
    let _ = (runtime, until);
    let pin = if coupled { volume.pin_coupled_local_flush_map(&guard) }
        else { volume.pin_local_flush_map(&guard) }.map_err(map_pool_runtime_error)?;
    Ok((guard, pin))
}

// A ready slot or serial permit still owns the leaf pack across this read.
fn verify_standalone_early_map<'owner, 'volume>(
    runtime: &'owner SharedPoolRuntime,
    prepared: tidefs_pool_runtime::PreparedLocalVolumeFlush<'volume>,
    guard: MutexGuard<'owner, PoolRuntime>,
    until: Instant,
) -> Result<(MutexGuard<'owner, PoolRuntime>, tidefs_pool_runtime::PreparedLocalVolumeFlush<'volume>), BackendError> {
    #[cfg(target_os = "linux")]
    let (guard, pin) = if prepared.needs_flush_map() {
        pin_standalone_early_map(runtime, prepared.volume(), guard, true, until)?
    } else { (guard, None) };
    #[cfg(not(target_os = "linux"))]
    let (guard, pin) = {
        let pin = prepared.pin_map(&guard).map_err(map_pool_runtime_error)?;
        (guard, pin)
    };
    let Some(pinned) = pin else {
        return Ok((guard, prepared));
    };
    read_standalone_early_map(runtime, prepared, guard, pinned, until)
}

fn read_standalone_early_map<'owner, 'volume>(
    runtime: &'owner SharedPoolRuntime,
    mut prepared: tidefs_pool_runtime::PreparedLocalVolumeFlush<'volume>,
    guard: MutexGuard<'owner, PoolRuntime>,
    pinned: tidefs_pool_runtime::PinnedLocalFlushMap,
    until: Instant,
) -> Result<(MutexGuard<'owner, PoolRuntime>, tidefs_pool_runtime::PreparedLocalVolumeFlush<'volume>), BackendError> {
    let admission = guard.standalone_checkpoint_admission();
    #[cfg(target_os = "linux")]
    let host = runtime.host.get();
    drop(guard);
    let read = read_standalone_flush_map(pinned, &admission, until,
        #[cfg(target_os = "linux")] host)?;
    if let Some(read) = read {
        prepared = prepared.with_read_map(read).map_err(map_pool_runtime_error)?;
    }
    Ok((lock_volume_flush_owner(runtime, until)?, prepared))
}

fn read_standalone_flush_map(pinned: tidefs_pool_runtime::PinnedLocalFlushMap,
    admission: &tidefs_pool_runtime::StandaloneCheckpointAdmission, until: Instant,
    #[cfg(target_os = "linux")] host: Option<&tidefs_local_object_store::host_io::HostIo>,
) -> Result<Option<tidefs_pool_runtime::ReadLocalFlushMap>, BackendError> {
    if Instant::now() >= until {
        drop(pinned);
        admission.read_stage_finished();
        return Err(volume_flush_refused());
    }
    #[cfg(target_os = "linux")]
    let read = if let Some(host) = host {
        pinned.read_hosted_until(host, until).map(Some)
    } else { Ok(pinned.read()) };
    #[cfg(not(target_os = "linux"))]
    let read: tidefs_pool_runtime::Result<_> = Ok(pinned.read());
    admission.read_stage_finished();
    read.map_err(map_pool_runtime_error)
}

fn flush_standalone_volume<'a>(
    runtime: &'a SharedPoolRuntime,
    volume: &mut PoolVolume,
    mut guard: MutexGuard<'a, PoolRuntime>,
    until: Instant,
) -> Result<(), BackendError> {
    let admission = guard.standalone_checkpoint_admission();
    while volume.clean_flush_waits_for_checkpoint(&guard) {
        drop(guard);
        if !admission.wait_open_until(until) { return Err(volume_flush_refused()); }
        guard = lock_volume_flush_owner(runtime, until)?;
    }
    if can_prepare_standalone_flush(runtime, &guard) {
        let pack = volume.can_prepare_local_flush();
        let permit = if pack && !guard.can_protect_ordinary_root() {
            // The mirror already paid this preparation permit on the serial
            // path. Holding both read pins does not replace it.
            let Ok(permit) = runtime.early_serial.try_lock() else {
                return guarded_standalone_flush(runtime, volume, guard, until);
            };
            Some(permit)
        } else {
            None
        };
        let (next, pinned) = pin_standalone_early_map(runtime, volume, guard, permit.is_some(), until)?;
        guard = next;
        if pinned.is_some() || pack {
            let permit = if pinned.is_some() || permit.is_some() {
                permit
            } else {
                let Ok(permit) = runtime.early_serial.try_lock() else {
                    return guarded_standalone_flush(runtime, volume, guard, until);
                };
                Some(permit)
            };
            #[cfg(target_os = "linux")]
            let host = runtime.host.get();
            drop(guard);
            if let Some(pinned) = pinned {
                let read = read_standalone_flush_map(pinned, &admission, until,
                    #[cfg(target_os = "linux")] host)?;
                if let Some(read) = read {
                    let prepared = read.prepare(volume).map_err(map_pool_runtime_error)?;
                    let guard = lock_volume_flush_owner(runtime, until)?;
                    return publish_standalone_pack(runtime, prepared, guard, until);
                }
            }
            // A declined map walk dropped its pin. It cannot fund a serial pack.
            let permit = permit.or_else(|| runtime.early_serial.try_lock().ok());
            if let Some(_permit) = permit {
                if let Some(prepared) = volume.prepare_local_flush() {
                    let guard = lock_volume_flush_owner(runtime, until)?;
                    return publish_standalone_pack(runtime, prepared, guard, until);
                }
            }
            guard = lock_volume_flush_owner(runtime, until)?;
        }
    }
    guarded_standalone_flush(runtime, volume, guard, until)
}

#[cfg(target_os = "linux")]
fn with_hosted_read_runtime<T>(owner: &PoolVolumeOwner, deadline: Instant,
    read: impl FnOnce(&PoolRuntime) -> Result<T, BackendError>,
) -> Result<T, BackendError> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(hosted_read_timeout()); }
        owner.check_volume_host_live()?;
        match owner {
            PoolVolumeOwner::Standalone(runtime) => match runtime.try_lock() {
                Ok(mut guard) => {
                    runtime.check_host_under_owner(&mut guard)?;
                    if Instant::now() >= deadline { return Err(hosted_read_timeout()); }
                    return read(&guard);
                }
                Err(std::sync::TryLockError::WouldBlock) => (),
                Err(std::sync::TryLockError::Poisoned(_)) => return Err(poisoned_pool_owner()),
            },
            PoolVolumeOwner::Mounted(shared) => {
                if let Some(guard) = shared.try_borrow_volume().map_err(map_filesystem_error)? {
                    if Instant::now() >= deadline { return Err(hosted_read_timeout()); }
                    return read(guard.pool_runtime());
                }
            }
        }
        std::thread::sleep(left.min(Duration::from_millis(1)));
    }
}

#[cfg(target_os = "linux")]
fn hosted_read_terminal(error: tidefs_pool_runtime::PoolRuntimeError) -> BackendError {
    // These are observations after admission, not a lane refusal. Even
    // WouldBlock from the member is terminal for this specific request.
    match error {
        tidefs_pool_runtime::PoolRuntimeError::Bounds => BackendError::OutOfBounds,
        tidefs_pool_runtime::PoolRuntimeError::Store(tidefs_local_object_store::StoreError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::TimedOut => hosted_read_timeout(),
        error => BackendError::Io(std::io::Error::other(error)),
    }
}

#[cfg(target_os = "linux")]
fn hosted_read_timeout() -> BackendError {
    BackendError::Io(std::io::Error::from_raw_os_error(libc::ETIMEDOUT))
}

fn private_volume_read(owner: &PoolVolumeOwner, volume: &PoolVolume, start: u64, count: u64)
    -> Result<Option<Vec<u8>>, BackendError>
{
    // The local export owns the dirty bytes and the mapless view. Neither
    // source needs a current Pool turn or a member job to supply the bytes.
    match volume.read_pending_export_blocks(start, count, matches!(owner, PoolVolumeOwner::Standalone(_)))
        .map_err(map_pool_runtime_error)? {
        Some(bytes) => Ok(Some(bytes)),
        None => volume.read_mapless_export_blocks(start, count).map_err(map_pool_runtime_error),
    }
}

#[cfg(target_os = "linux")]
fn reserve_volume_delivery(owner: &PoolVolumeOwner, host: &tidefs_local_object_store::host_io::HostIo,
    len: usize, deadline: Instant) -> Result<Option<tidefs_local_object_store::host_io::ReadScratch>, BackendError>
{
    if len == 0 { return Ok(None); }
    loop {
        owner.check_volume_host_live()?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(hosted_read_timeout()); }
        if let Some(debit) = host.reserve_read_scratch(len as u64) { return Ok(Some(debit)); }
        std::thread::sleep(left.min(Duration::from_millis(1)));
    }
}

#[cfg(target_os = "linux")]
fn hosted_volume_read(
    owner: &PoolVolumeOwner,
    host: &tidefs_local_object_store::host_io::HostIo,
    volume: &PoolVolume,
    start: u64,
    count: u64,
) -> Result<(Vec<u8>, Option<Arc<tidefs_local_object_store::host_io::ReadScratch>>), BackendError> {
    use tidefs_pool_runtime::{HostedReadPreflight::*, HostedVolumeSelection};
    let deadline = Instant::now() + Duration::from_secs(30);
    let yield_unposted = || std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(1)));
    let guarded = || loop {
        let result = with_hosted_read_runtime(owner, deadline, |runtime| {
            volume.check_hosted_view(runtime).map_err(hosted_read_terminal)?;
            if runtime.standalone_checkpoint_closed() || runtime.volume_turn_held() { return Ok(None); }
            volume.read_blocks(runtime, start, count).map(Some).map_err(hosted_read_terminal)
        })?;
        if let Some(bytes) = result { return Ok(bytes); }
        yield_unposted();
    };
    // Reject invalid ranges before waiting for bytes. A private read uses
    // only its output charge; on a miss the Runtime quotes the full read.
    let geometry = volume.geometry();
    if start.checked_add(count).is_none_or(|end| end > geometry.block_count()) {
        return Err(BackendError::OutOfBounds);
    }
    let block_size = geometry.block_size_bytes as usize;
    let range_bytes = |blocks| usize::try_from(blocks).ok().and_then(|n| n.checked_mul(block_size))
        .ok_or(BackendError::OutOfBounds);
    range_bytes(start)?;
    let len = range_bytes(count)?;
    let debit = reserve_volume_delivery(owner, host, len, deadline)?;
    if let Some(bytes) = private_volume_read(owner, volume, start, count)? {
        owner.check_volume_host_live()?;
        if Instant::now() >= deadline { return Err(hosted_read_timeout()); }
        return Ok((bytes, debit.map(Arc::new)));
    }
    drop(debit);

    let completed = 'request: loop {
        let (map, admission) = with_hosted_read_runtime(owner, deadline, |runtime| {
            let map = volume.prepare_hosted_map(runtime, host, start, count, deadline).map_err(hosted_read_terminal)?;
            Ok((map, owner.standalone_read_admission(runtime)))
        })?;
        let map = match map {
            Ready(map) => map,
            BusyUnposted | StaleView => { yield_unposted(); continue; }
            Unsupported => {
                let debit = reserve_volume_delivery(owner, host, len, deadline)?;
                break guarded().map(|bytes| (bytes, debit.map(Arc::new)));
            }
        };
        let released = || {
            if let Some(admission) = &admission { admission.read_stage_finished(); }
        };
        let map = map.read_hosted();
        released();
        let map = map.map_err(hosted_read_terminal)?;
        owner.check_volume_host_live()?;
        let payload = loop {
            match with_hosted_read_runtime(owner, deadline, |runtime| {
                map.prepare_hosted_payload(runtime).map_err(hosted_read_terminal)
            })? {
                Ready(HostedVolumeSelection::Hole(len)) => break 'request Ok((vec![0; len], Some(map.delivery_debit()))),
                Ready(HostedVolumeSelection::Complete(bytes)) => break 'request Ok((bytes, Some(map.delivery_debit()))),
                Ready(HostedVolumeSelection::Detached(payload)) => break payload,
                BusyUnposted => yield_unposted(),
                StaleView => { yield_unposted(); continue 'request; }
                Unsupported => break 'request guarded().map(|bytes| (bytes, Some(map.delivery_debit()))),
            }
        };
        let reply = payload.read();
        released();
        let mut reply = reply.map_err(hosted_read_terminal)?;
        owner.check_volume_host_live()?;
        loop {
            match with_hosted_read_runtime(owner, deadline, |runtime| reply.finish(runtime).map_err(hosted_read_terminal))? {
                Ready(bytes) => break 'request Ok((bytes, Some(map.delivery_debit()))),
                BusyUnposted => yield_unposted(),
                StaleView => { yield_unposted(); continue 'request; }
                Unsupported => break 'request Err(BackendError::Io(std::io::Error::from_raw_os_error(libc::EIO))),
            }
        }
    };
    completed.and_then(|(bytes, debit)| {
        owner.check_volume_host_live()?;
        if Instant::now() >= deadline { return Err(hosted_read_timeout()); }
        Ok((bytes, debit))
    })
}

#[cfg(target_os = "linux")]
fn hosted_volume_write(
    owner: &PoolVolumeOwner,
    host: &tidefs_local_object_store::host_io::HostIo,
    volume: &PoolVolume,
    start: u64,
    payload: &[u8],
    until: Instant,
) -> Result<Option<tidefs_local_object_store::pool::HostedVolumeWrite>, BackendError> {
    use tidefs_local_object_store::pool::prepare_hosted_volume_write;
    let private = volume.hosted_write_can_prepare_private(start, payload.len());
    owner.with_volume_input(private, until, |runtime| {
        volume.check_hosted_write(runtime, start, payload.len()).map_err(map_pool_runtime_error)
    })?;
    let prepared = prepare_volume_input_once(payload, until, |bytes| {
        prepare_hosted_volume_write(host, bytes, until).map_err(map_hosted_volume_io)
    });
    owner.check_volume_host_live()?;
    prepared
}

/// The queue's exact user-copy bytes remain exclusively borrowed until the
/// whole edit consumes them. Prepare only if the resulting single sealed
/// image can replace that borrow, never several pieces to throw away.
#[cfg(target_os = "linux")]
fn prepare_volume_input_once<T>(payload: &[u8], until: Instant,
    prepare: impl FnOnce(&[u8]) -> Result<T, BackendError>,
) -> Result<Option<T>, BackendError> {
    check_volume_admission_deadline(until)?;
    if payload.len() > tidefs_local_object_store::host_io::MAX_IMAGE { return Ok(None); }
    prepare(payload).map(Some)
}

#[cfg(target_os = "linux")]
fn map_hosted_volume_io(error: std::io::Error) -> BackendError {
    if error.kind() == std::io::ErrorKind::TimedOut {
        BackendError::Io(std::io::Error::from_raw_os_error(libc::ETIMEDOUT))
    } else if error.kind() == std::io::ErrorKind::WouldBlock {
        BackendError::Io(std::io::Error::from_raw_os_error(libc::EAGAIN))
    } else {
        BackendError::Io(error)
    }
}

// Only the selector gate can yield. Never put an edit, media transfer,
// authority check or barrier in this loop. In particular EAGAIN from a
// provider is not evidence that a command did not run.
#[cfg(target_os = "linux")]
fn wait_volume_admission<T>(
    until: Instant,
    mut acquire: impl FnMut() -> Result<Option<T>, BackendError>,
) -> Result<T, BackendError> {
    loop {
        check_volume_admission_deadline(until)?;
        let candidate = acquire()?;
        check_volume_admission_deadline(until)?;
        if let Some(guard) = candidate { return Ok(guard); }
        std::thread::sleep(until.saturating_duration_since(Instant::now()).min(Duration::from_millis(1)));
    }
}

fn check_volume_admission_deadline(until: Instant) -> Result<(), BackendError> {
    if Instant::now() >= until {
        return Err(map_pool_runtime_error(tidefs_pool_runtime::PoolRuntimeError::volume_selector_busy()));
    }
    Ok(())
}

// A detached image or leaf walk retains the same exclusively borrowed
// export. Recheck the import and mutation fence on every owner acquisition;
// the caller still authenticates the exact leaf births before staging.
fn mounted_volume_owner<'a>(
    owner: &'a tidefs_local_filesystem::SharedPoolDatasetOwner,
    operation: &'static str,
    local: bool,
    buffered: bool,
    until: Instant,
) -> Result<(tidefs_local_filesystem::SharedPoolOwnerGuard<'a>, bool), BackendError> {
    let acquire = || -> Result<_, BackendError> {
        #[cfg(target_os = "linux")]
        let Some(guard) = owner.try_borrow_volume().map_err(map_filesystem_error)? else { return Ok(None); };
        #[cfg(not(target_os = "linux"))]
        let guard = owner.borrow();
        guard.ensure_volume_admission(operation).map_err(map_filesystem_error)?;
        #[cfg(target_os = "linux")]
        if local {
            return Ok(match guard.pool_runtime().volume_staging_route(buffered) {
                std::task::Poll::Pending => None,
                std::task::Poll::Ready(private) => Some((guard, private)),
            });
        }
        Ok(Some((guard, false)))
    };
    #[cfg(target_os = "linux")]
    { wait_volume_admission(until, acquire) }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (local, buffered, until);
        acquire()?.ok_or(BackendError::BackingStoreUnavailable)
    }
}

fn apply_mounted_volume_edit(
    owner: &tidefs_local_filesystem::SharedPoolDatasetOwner,
    mut edit: tidefs_pool_runtime::PlannedLocalVolumeEdit<'_, '_>,
    local: bool,
    operation: &'static str,
    until: Instant,
) -> Result<(), BackendError> {
    #[cfg(target_os = "linux")]
    let private = local && edit.can_stage_file_sibling();
    #[cfg(not(target_os = "linux"))]
    let private = false;
    let (mut guard, _private_turn) = mounted_volume_owner(owner, operation, local, private, until)?;
    #[cfg(target_os = "linux")]
    if _private_turn {
        match edit.stage_file_sibling(guard, |guard| guard.pool_runtime()) {
            Ok(true) => return Ok(()),
            // File-body funding is an ordinary ledger check. It can
            // refuse cleanly even though the private route was open.
            Ok(false) | Err(tidefs_pool_runtime::PoolRuntimeError::PhysicalNoSpace { .. }) => (),
            Err(error) => return Err(map_pool_runtime_error(error)),
        }
        guard = mounted_volume_owner(owner, operation, local, false, until)?.0;
    }
    if local {
        guard.checkpoint_before_mounted_volume_write(&mut edit).map_err(map_filesystem_error)?;
    }
    check_volume_admission_deadline(until)?;
    let edit = if local {
        use tidefs_pool_runtime::LocalVolumeLeafAdmission;
        #[cfg(target_os = "linux")]
        let hosted = owner.host_io().filter(|_| guard.pool_runtime().pool().has_single_raw_checkpoint_inventory());
        match edit.pin_fresh_leaves(guard.pool_runtime()).map_err(map_pool_runtime_error)? {
            LocalVolumeLeafAdmission::Guarded(edit) => {
                #[cfg(target_os = "linux")]
                if hosted.is_some() && edit.can_capture_fresh_leaves() {
                    return Err(BackendError::BackingStoreUnavailable);
                }
                edit
            }
            LocalVolumeLeafAdmission::Pinned(pinned) => {
                drop(guard);
                #[cfg(target_os = "linux")]
                let read = if let Some(host) = hosted {
                    let result = pinned.read_hosted_until(host, until);
                    owner.check_volume_host_live().map_err(map_filesystem_error)?;
                    result.map_err(hosted_read_terminal)?
                } else {
                    pinned.read()
                };
                #[cfg(not(target_os = "linux"))]
                let read = pinned.read();
                guard = mounted_volume_owner(owner, operation, local, false, until)?.0;
                #[cfg(target_os = "linux")]
                let edit = if hosted.is_some() {
                    read.finish_hosted(guard.pool_runtime()).map_err(map_pool_runtime_error)?
                } else {
                    read.finish(guard.pool_runtime()).map_err(map_pool_runtime_error)?
                };
                #[cfg(not(target_os = "linux"))]
                let edit = read.finish(guard.pool_runtime()).map_err(map_pool_runtime_error)?;
                edit
            }
        }
    } else {
        edit
    };
    let (guard, mut edit) = if local && edit.can_capture_fresh_leaves() {
        let captured = edit.capture_fresh_leaves(guard.pool_runtime()).map_err(map_pool_runtime_error)?;
        drop(guard);
        let edit = captured.prepare().map_err(map_pool_runtime_error)?;
        let guard = mounted_volume_owner(owner, operation, local, false, until)?.0;
        (guard, edit)
    } else {
        (guard, edit)
    };
    check_volume_admission_deadline(until)?;
    let guard = match edit.stage_releasing_owner(guard, |guard| guard.pool_runtime()) {
        Err((held, error @ tidefs_pool_runtime::PoolRuntimeError::PhysicalNoSpace { .. })) if local => {
            let mut held = held;
            if !held.checkpoint_after_mounted_volume_refusal(&edit).map_err(map_filesystem_error)? {
                return Err(map_pool_runtime_error(error));
            }
            held
        }
        result => return result.map_err(|(_, error)| map_pool_runtime_error(error)),
    };
    guard.ensure_volume_admission(operation).map_err(map_filesystem_error)?;
    check_volume_admission_deadline(until)?;
    edit.stage_releasing_owner(guard, |guard| guard.pool_runtime())
        .map_err(|(_, error)| map_pool_runtime_error(error))
}

// New media work must not replace draining reads, including a retry or the
// next stage of a detached read. Terminal replies need no new media;
// clean FLUSH checks its own barrier admission.
fn lock_standalone_media(runtime: &SharedPoolRuntime) -> Result<MutexGuard<'_, PoolRuntime>, BackendError> {
    loop {
        let guard = lock_pool_runtime(runtime)?;
        if !guard.standalone_checkpoint_closed() {
            return Ok(guard);
        }
        let admission = guard.standalone_checkpoint_admission();
        drop(guard);
        admission.wait_open();
    }
}

fn lock_pool_runtime(
    runtime: &SharedPoolRuntime,
) -> Result<MutexGuard<'_, tidefs_pool_runtime::PoolRuntime>, BackendError> {
    let guard = runtime.lock().map_err(|_| poisoned_pool_owner())?;
    #[cfg(target_os = "linux")]
    let guard = {
        let mut guard = guard;
        runtime.check_host_under_owner(&mut guard)?;
        guard
    };
    Ok(guard)
}

fn poisoned_pool_owner() -> BackendError {
    BackendError::Other("shared Pool runtime lock poisoned".into())
}

fn validate_clustered_lease(
    runtime: &tidefs_pool_runtime::PoolRuntime,
    lease: &PoolLeaseToken,
    valid_until: Instant,
) -> Result<(), BackendError> {
    if !lease.is_valid() {
        return Err(BackendError::InvalidClusterAuthority(
            "lease identity is incomplete",
        ));
    }
    if lease.write_fence.epoch != lease.epoch || lease.write_fence.generation == 0 {
        return Err(BackendError::InvalidClusterAuthority(
            "write fence does not match the lease epoch",
        ));
    }
    if !lease.authorizes_pool(&runtime.pool().pool_guid()) {
        return Err(BackendError::InvalidClusterAuthority(
            "lease Pool GUID does not match the opened Pool",
        ));
    }
    if valid_until <= Instant::now() {
        return Err(BackendError::ClusterAuthorityExpired);
    }
    Ok(())
}

fn map_pool_runtime_error(error: tidefs_pool_runtime::PoolRuntimeError) -> BackendError {
    use tidefs_local_object_store::StoreError;
    use tidefs_pool_runtime::PoolRuntimeError;
    match error {
        PoolRuntimeError::Bounds => BackendError::OutOfBounds,
        #[cfg(target_os = "linux")]
        error if error.is_volume_selector_busy() => {
            // ublk consumes a raw errno; ErrorKind alone turns into EIO.
            BackendError::Io(std::io::Error::from_raw_os_error(libc::EAGAIN))
        }
        PoolRuntimeError::Io { source, .. } => BackendError::Io(source),
        PoolRuntimeError::VolumeAlreadyExported(_)
        | tidefs_pool_runtime::PoolRuntimeError::VolumeExportActive { .. } => {
            BackendError::AlreadyExported
        }
        PoolRuntimeError::PhysicalNoSpace { .. } => BackendError::NoSpace,
        PoolRuntimeError::Store(StoreError::NoSpace) => BackendError::NoSpace,
        // These failures come from the stored volume or its backing objects,
        // not from the sector range supplied by the kernel.
        error @ (PoolRuntimeError::CorruptRoot(_)
        | PoolRuntimeError::MissingRoot(_)
        | PoolRuntimeError::InvalidVolume(_)
        | PoolRuntimeError::Store(
            StoreError::Io { .. }
            | StoreError::CorruptHeader { .. }
            | StoreError::ChecksumMismatch { .. }
            | StoreError::ProductionIntegrityMismatch { .. }
            | StoreError::UnwrittenIntegrityTrailer { .. }
            | StoreError::ContentAddressMismatch { .. }
            | StoreError::ObjectChecksumMismatch { .. },
        )) => BackendError::Io(std::io::Error::other(error)),
        PoolRuntimeError::ExternalMutationAuthorityExpired { .. } => {
            BackendError::ClusterAuthorityExpired
        }
        error @ (PoolRuntimeError::PublicationOutcomeUncertain(_)
        | PoolRuntimeError::PublicationRequiresReopen) => {
            BackendError::Io(std::io::Error::other(error))
        }
        other => BackendError::Other(other.to_string()),
    }
}

fn map_filesystem_error(error: tidefs_local_filesystem::FileSystemError) -> BackendError {
    use tidefs_local_filesystem::FileSystemError;
    match error {
        #[cfg(target_os = "linux")]
        FileSystemError::DirtyAdmissionDeferred => {
            map_pool_runtime_error(tidefs_pool_runtime::PoolRuntimeError::volume_selector_busy())
        }
        FileSystemError::NoSpace { .. } => BackendError::NoSpace,
        FileSystemError::PoolRuntime(error) => map_pool_runtime_error(error),
        error @ (FileSystemError::PublishOutcomeUncertain { .. }
        | FileSystemError::MutationRequiresReopen { .. }) => {
            BackendError::Io(std::io::Error::other(error))
        }
        other => BackendError::Other(other.to_string()),
    }
}

// ── UblkIoBackend bridge adapter ─────────────────────────────────────

use tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::UblkIoBackend;

/// Newtype wrapper around [] that bridges the
/// crate-level [] trait, enabling the ublk IO ring handler
/// to dispatch reads, writes, flushes, discards, and write-zeroes
/// through the block-volume adapter core.
pub struct UblkIoFileImageBackend {
    pub image: BlockVolumeFileImage,
}

impl UblkIoFileImageBackend {
    #[must_use]
    pub fn new(image: BlockVolumeFileImage) -> Self {
        Self { image }
    }

    fn block_size(&self) -> u64 {
        self.image.geometry.block_size_bytes as u64
    }

    fn align_check(&self, byte_offset: u64, byte_len: u64) -> std::io::Result<()> {
        let bs = self.block_size();
        if bs == 0 || byte_offset % bs != 0 || byte_len % bs != 0 {
            return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
        }
        Ok(())
    }
    fn apply_range(
        &mut self,
        op: BlockVolumeRequestClass,
        byte_offset: u64,
        byte_len: u64,
    ) -> std::io::Result<()> {
        let bs = self.block_size();
        self.align_check(byte_offset, byte_len)?;
        let blocks = |bytes: u64| {
            usize::try_from(bytes / bs).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))
        };
        let range = BlockRangeRecord::new(blocks(byte_offset)?, blocks(byte_len)?);
        apply_image_range(&mut self.image, op, range, bs as usize)
    }
}

impl UblkIoBackend for UblkIoFileImageBackend {
    fn read(&mut self, byte_offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.align_check(byte_offset, buf.len() as u64)?;
        let bs = self.block_size();
        let start_block = usize::try_from(byte_offset / bs)
            .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let block_count = buf.len() / bs as usize;
        if block_count == 0 {
            return Ok(0);
        }
        let result = read_image(
            &self.image,
            BlockRangeRecord::new(start_block, block_count),
            Some(buf.len()),
        )
        .map_err(|e| match e {
            BlockVolumeFileImageError::Io(e) => e,
            _ => std::io::Error::from_raw_os_error(libc::EINVAL),
        })?;
        match (result.completion_class, result.payload) {
            (BlockVolumeCompletionClass::Completed, Some(bytes)) => {
                buf.copy_from_slice(&bytes);
                Ok(buf.len())
            }
            (BlockVolumeCompletionClass::RefusedOutOfBounds, _) => {
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            }
            _ => Err(std::io::Error::from_raw_os_error(libc::EIO)),
        }
    }

    fn write(&mut self, byte_offset: u64, data: &[u8]) -> std::io::Result<usize> {
        self.align_check(byte_offset, data.len() as u64)?;
        if data.is_empty() {
            return Ok(0);
        }
        let unit = self.image.geometry.block_size_bytes;
        let start = usize::try_from(byte_offset / self.block_size())
            .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        match write_image(&mut self.image, start, data, unit)?.completion_class {
            BlockVolumeCompletionClass::Completed => Ok(data.len()),
            BlockVolumeCompletionClass::RefusedOutOfBounds
            | BlockVolumeCompletionClass::RefusedMisalignedRange => {
                Err(std::io::Error::from_raw_os_error(libc::EINVAL))
            }
            _ => Err(std::io::Error::from_raw_os_error(libc::EIO)),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.image.flush() {
            Ok(_plan) => Ok(()),
            Err(BlockVolumeFileImageError::Io(io)) => Err(io),
            Err(_) => Err(std::io::Error::other("flush failed")),
        }
    }

    fn flush_write_barrier(&mut self) -> std::io::Result<()> {
        use std::os::fd::AsFd;
        crate::backing_access::check(self.image.as_fd(), false)?;
        self.flush()
    }

    fn discard(&mut self, byte_offset: u64, byte_len: u64) -> std::io::Result<()> {
        self.apply_range(BlockVolumeRequestClass::Discard, byte_offset, byte_len)
    }

    fn write_zeroes(&mut self, byte_offset: u64, byte_len: u64) -> std::io::Result<()> {
        self.apply_range(BlockVolumeRequestClass::WriteZeroes, byte_offset, byte_len)
    }
}

#[cfg(all(test, target_os = "linux", feature = "ublk-host"))]
#[path = "storage_backend/pack_ublk_test.rs"]
mod pack_ublk_test;

#[cfg(test)]
mod ublk_io_backend_tests {
    use super::*;
    use tidefs_block_volume_adapter_core::{BlockVolumeGeometryRecord, BlockVolumeId};
    use tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::{
        dispatch_io, UblkIoDescriptor, UblkIoOp,
    };
    use tidefs_ublk_abi::{
        UBLK_IO_OP_DISCARD, UBLK_IO_OP_FLUSH, UBLK_IO_OP_READ, UBLK_IO_OP_WRITE,
        UBLK_IO_OP_WRITE_ZEROES,
    };

    #[cfg(target_os = "linux")]
    #[test]
    fn whole_volume_input_never_posts_discarded_images_or_falls_back_after_failure() {
        use tidefs_local_object_store::host_io::MAX_IMAGE;
        let payload = vec![0x67; 2 * MAX_IMAGE];
        let until = Instant::now() + Duration::from_secs(5);
        let mut posts = 0;
        let large = prepare_volume_input_once(&payload, until, |_| {
            posts += 1;
            Ok(())
        }).unwrap();
        assert_eq!(posts, 0);
        assert!(large.is_none(), "the atomic edit must consume the entire original borrow");
        let small = prepare_volume_input_once(&payload[..MAX_IMAGE], until, |input| {
            posts += 1;
            assert_eq!(input.as_ptr(), payload.as_ptr());
            assert_eq!(input.len(), MAX_IMAGE);
            Ok(42)
        }).unwrap();
        assert_eq!((small, posts), (Some(42), 1));
        let failure = prepare_volume_input_once::<()>(&payload[..MAX_IMAGE], until, |_| {
            posts += 1;
            Err(BackendError::Io(std::io::Error::from_raw_os_error(libc::EIO)))
        });
        assert!(matches!(failure, Err(BackendError::Io(error)) if error.raw_os_error() == Some(libc::EIO)));
        assert_eq!(posts, 2);
        assert!(prepare_volume_input_once::<()>(&payload, Instant::now(), |_| panic!("expired input posted")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn selector_admission_rejoins_without_replaying_io_or_hiding_errors() {
        let mut turns = 0;
        let image = Box::new([0x4bu8; 4096]);
        let original = image.as_ptr();
        let mut held = Some(image);
        let admitted = wait_volume_admission(Instant::now() + Duration::from_secs(1), || {
            turns += 1;
            if turns == 1 { return Ok(None); }
            Ok(held.take())
        }).unwrap();
        assert_eq!(turns, 2);
        assert_eq!(admitted.as_ptr(), original);
        assert_eq!(admitted[0], 0x4b);

        let timeout = wait_volume_admission::<()>(Instant::now(), || Ok(None));
        assert!(matches!(timeout, Err(BackendError::Io(e)) if e.raw_os_error() == Some(libc::EAGAIN)));
        for errno in [libc::EAGAIN, libc::EIO] {
            let mut attempts = 0;
            let result = wait_volume_admission::<()>(Instant::now() + Duration::from_secs(1), || {
                attempts += 1;
                Err(BackendError::Io(std::io::Error::from_raw_os_error(errno)))
            });
            assert_eq!(attempts, 1, "provider errno is not admission evidence");
            assert!(matches!(result, Err(BackendError::Io(e)) if e.raw_os_error() == Some(errno)));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mounted_volume_selector_pause_keeps_a_retryable_os_errno() {
        use tidefs_local_filesystem::FileSystemError;
        use tidefs_pool_runtime::PoolRuntimeError;
        let error = map_filesystem_error(FileSystemError::PoolRuntime(PoolRuntimeError::volume_selector_busy()));
        assert!(matches!(error, BackendError::Io(error) if error.raw_os_error() == Some(libc::EAGAIN)));
        let error = map_filesystem_error(FileSystemError::PoolRuntime(PoolRuntimeError::PublicationRequiresReopen));
        assert!(matches!(error, BackendError::Io(error) if error.raw_os_error() != Some(libc::EAGAIN)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_treats_busy_as_deferral_but_poison_as_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("member.img");
        std::fs::File::create(&image).unwrap().set_len(64 << 20).unwrap();
        let runtime = PoolRuntime::open_block_devices(
            dir.path(), &[image], "tidefs", Default::default(), &Default::default(),
        ).unwrap();
        let runtime = StandalonePoolRuntime::new(runtime);
        let guard = runtime.lock().unwrap();
        assert!(runtime.try_service_idle().is_none());
        drop(guard);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = runtime.lock().unwrap();
            panic!("poison the exact Pool owner");
        }));
        assert!(matches!(runtime.try_service_idle(), Some(Err((
            tidefs_pool_runtime::PoolRuntimeError::PublicationRequiresReopen, false)))));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires production provider and a settled singleton seed in TIDEFS_TEST_SHARED_REPACK_SEED"]
    fn standalone_repack_uses_the_pool_plan_and_rebalance_after_contention() {
        use tidefs_local_object_store::host_io::Lane;
        let seed = std::env::var_os("TIDEFS_TEST_SHARED_REPACK_SEED").expect("prepared singleton member");
        assert!(std::fs::metadata(&seed).unwrap().is_file());
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("member.img");
        std::fs::copy(seed, &image).unwrap();
        let owner = PoolRuntime::open_block_devices(
            dir.path(), &[image], "tidefs", Default::default(), &Default::default(),
        ).unwrap();
        let claim = std::fs::File::create(dir.path().join("host-claim")).unwrap();
        rustix::fs::flock(&claim, rustix::fs::FlockOperation::LockShared).unwrap();
        owner.pool().admit_fixture_host(claim).unwrap();
        let runtime = StandalonePoolRuntime::new(owner);
        let host = runtime.join_host_io(true).unwrap().unwrap();
        let resource = || host.activity().find(|&(lane, ..)| lane == "rebalance").unwrap().3;
        let generation = {
            let mut owner = runtime.lock().unwrap();
            let turn = host.transactions().try_maintenance().unwrap();
            assert!(owner.prepare_standalone_raw_idle(&turn).unwrap().is_some(), "seed must have an exact idle copy plan");
            owner.generation()
        };
        let before = resource();
        let busy = host.reserve(Lane::Rebalance).unwrap().unwrap();
        assert!(runtime.try_service_idle().is_none());
        assert_eq!(resource(), before);
        drop(busy);
        assert!(matches!(runtime.try_service_idle(), Some(Ok(()))));
        assert!(resource() > before + 1, "source observation alone is not relocation");
        assert_eq!(runtime.lock().unwrap().generation(), generation);
        runtime.retire_host_io().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn read_only_registration_leaves_the_raw_runway_cold() {
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("member.img");
        std::fs::File::create_new(&image).unwrap().set_len(64 << 20).unwrap();
        // Even a write-capable import must not warm storage on behalf of
        // a read-only carrier.
        let runtime = PoolRuntime::open_block_devices(
            dir.path(), &[image], "trial", PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        let before = runtime.pool().raw_member_next_records();
        runtime.pool().admit_fixture_host(std::fs::File::create(dir.path().join("host-claim")).unwrap()).unwrap();
        let runtime = StandalonePoolRuntime::new(runtime);
        let host = runtime.join_host_io(false).unwrap().expect("raw singleton import");
        assert!(!host.lost());
        let owner = runtime.lock().unwrap();
        assert_eq!(owner.pool().raw_member_next_records(), before);
        assert!(!owner.pool().raw_primary_store().raw_hosted_runway_ready(0));
        drop(owner);
        runtime.retire_host_io().unwrap();
    }

    // Real Pool, provider and carrier. Observe the first install and its
    // later checkpoint barriers separately from preparing the write input.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn standalone_registered_serial_and_joint_barriers_have_one_owner() {
        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
        use tidefs_local_object_store::{PoolRedundancyPolicy, StoreOptions};
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path();
        let image = directory.join("member.img");
        std::fs::File::create_new(&image).unwrap().set_len(64 << 20).unwrap();
        let member = image.as_path();
        let mut runtime = PoolRuntime::open_block_devices(
            directory, &[member.to_path_buf()], "trial", PoolRedundancyPolicy::default(), &StoreOptions::default(),
        ).unwrap();
        for (byte, name) in [(21, "left"), (22, "right")] {
            runtime.create_volume(name, DatasetId::from_bytes([byte; 16]), 4 << 20, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local).unwrap();
        }
        assert!(!runtime.pool().raw_primary_store().raw_hosted_runway_ready(0));
        let runtime = Arc::new(StandalonePoolRuntime::new(runtime));
        let fence = std::fs::File::create(directory.join("host-claim")).unwrap();
        runtime.owner.lock().unwrap().pool().admit_fixture_host(fence).unwrap();
        let host = runtime.join_host_io(true).unwrap().expect("raw singleton import");
        assert!(runtime.owner.lock().unwrap().pool().raw_primary_store().raw_hosted_runway_ready(0),
            "the real registration, not a fixture warmup, funds the first detached install");
        let mut left = PoolVolumeBackend::open_shared(runtime.clone(), "left", false).unwrap();
        let mut right = PoolVolumeBackend::open_shared(runtime.clone(), "right", false).unwrap();
        let barriers = || host.activity().filter(|row| row.0 == "barrier").map(|row| row.3).sum::<u64>();
        left.write_blocks(0, &[0x4c; 4096], 4096).unwrap();
        let first = barriers();
        let installs = || host.activity().filter(|row| row.0 == "write").map(|row| row.3).sum::<u64>();
        let before_install = installs();
        left.flush().unwrap();
        assert!(installs() > before_install, "first eligible FLUSH must use the detached WRITE, not only a combined barrier");
        assert!(barriers() > first, "a serial dirty FLUSH must reach the registered provider");
        {
            let owner = runtime.lock().unwrap();
            let clean = owner.open_volume("left").unwrap();
            assert_eq!(clean.read_blocks(&owner, 0, 1).unwrap(), [0x4c; 4096]);
        }

        // Under a single owner, wait for an actual offered peer, not the
        // follower's initial packing announcement. Neither export may
        // subsequently post its private checkpoint on joint success.
        left.write_blocks(0, &[0x55; 4096], 4096).unwrap();
        right.write_blocks(0, &[0x66; 4096], 4096).unwrap();
        let before = barriers();
        std::thread::scope(|scope| {
            let guard = runtime.lock().unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            let leader = scope.spawn(|| left.flush());
            while !matches!(*runtime.ready.lock().unwrap(), ReadyVolumeFlush::Open) {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            let follower = scope.spawn(|| right.flush());
            loop {
                let peer = match &*runtime.ready.lock().unwrap() {
                    ReadyVolumeFlush::Paired(peer) => Some(Arc::clone(peer)),
                    _ => None,
                };
                if peer.is_some_and(|peer| matches!(*peer.state.lock().unwrap(), VolumeFlushHandoff::Offered(..))) {
                    break;
                }
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            drop(guard);
            leader.join().unwrap().unwrap();
            follower.join().unwrap().unwrap();
        });
        assert_eq!(barriers(), before, "a joint result must not fall through to a private post");
        assert!(matches!(*runtime.ready.lock().unwrap(), ReadyVolumeFlush::Idle));
        drop((left, right));
        let owner = runtime.lock().unwrap();
        for (name, value) in [("left", 0x55u8), ("right", 0x66)] {
            let clean = owner.open_volume(name).unwrap();
            assert_eq!(clean.read_blocks(&owner, 0, 1).unwrap(), [value; 4096]);
        }
        drop(owner);
        assert!(!host.lost());
    }

    #[test]
    fn idle_writeback_error_survives_until_the_next_client_or_final_barrier() {
        use tidefs_dataset_lifecycle::{DatasetFlags, DatasetId, SyncGuarantee};
        use tidefs_local_filesystem::{PoolDatasetOwner, RootAuthenticationKey, SharedPoolDatasetOwner};

        let dir = tempfile::tempdir().unwrap();
        let mut owner = PoolDatasetOwner::open_with_root_authentication_key(
            dir.path(), Default::default(), RootAuthenticationKey::demo_key(),
        ).unwrap();
        owner.create_volume_dataset(
            "vol", DatasetId::from_bytes([14; 16]), 4 << 20, Vec::new(), DatasetFlags::NONE, SyncGuarantee::Local,
        ).unwrap();
        let owner = SharedPoolDatasetOwner::new(owner);
        let mut backend = PoolVolumeBackend::open_mounted(owner.clone(), "vol", false).unwrap();
        let before = owner.borrow().pool_runtime().generation();
        backend.write_blocks(0, &[0x37; 4096], 4096).unwrap();
        backend.service_writeback(true); // No mirror pressure: this must stay buffered.
        assert_eq!(owner.borrow().pool_runtime().generation(), before);

        // Inject the result at the boundary between the idle turn and FLUSH.
        backend.writeback_error = Some(BackendError::NoSpace);
        assert!(matches!(backend.write_blocks(0, &[0x59; 4096], 4096), Err(BackendError::NoSpace)));
        assert!(matches!(backend.discard_blocks(0, 1, 4096), Err(BackendError::NoSpace)));
        backend.service_writeback(false);
        assert!(matches!(backend.flush(), Err(BackendError::NoSpace)));
        assert_eq!(owner.borrow().pool_runtime().generation(), before);
        assert_eq!(&*backend.read_blocks(0, 1, 4096).unwrap().payload.unwrap(), &[0x37; 4096]);
        backend.flush().unwrap();
        assert!(owner.borrow().pool_runtime().generation() > before);

        backend.writeback_error = Some(BackendError::Io(std::io::Error::from_raw_os_error(libc::EIO)));
        assert!(matches!(backend.write_zeroes(0, 1, 4096), Err(BackendError::Io(e)) if e.raw_os_error() == Some(libc::EIO)));
        backend.service_writeback(true);
        assert!(matches!(backend.final_flush(), Err(BackendError::Io(e)) if e.raw_os_error() == Some(libc::EIO)));
    }

    #[test]
    fn named_volume_corruption_is_backing_io_not_an_invalid_range() {
        use tidefs_pool_runtime::PoolRuntimeError;
        let error = map_pool_runtime_error(PoolRuntimeError::CorruptRoot("missing payload"));
        let BackendError::Io(error) = error else {
            panic!("expected backing I/O error, got {error}");
        };
        assert_eq!(error.raw_os_error(), None);
        assert!(error.to_string().contains("missing payload"));
        assert!(matches!(map_pool_runtime_error(PoolRuntimeError::Bounds), BackendError::OutOfBounds));
        assert!(matches!(map_pool_runtime_error(PoolRuntimeError::Store(
            tidefs_local_object_store::StoreError::NoSpace,
        )), BackendError::NoSpace));
    }

    fn test_backend() -> (tempfile::TempDir, UblkIoFileImageBackend) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ublk-backend-test.img");
        let geometry = BlockVolumeGeometryRecord::new(BlockVolumeId::new(401_100), 4096, 64, 1);
        let image =
            BlockVolumeFileImage::create_zeroed(&path, geometry).expect("create test image");
        (dir, UblkIoFileImageBackend::new(image))
    }

    fn make_io_desc(op: u8, start_sector: u64, sector_count: u32) -> UblkIoDescriptor {
        use tidefs_ublk_abi::UblkSrvIoDesc;
        let raw = UblkSrvIoDesc {
            op_flags: op as u32,
            count_or_zones: sector_count,
            start_sector,
            addr: if UblkIoOp::from_opcode(op).expects_buffer() {
                0x1000_0000
            } else {
                0
            },
        };
        UblkIoDescriptor::from_desc(0, 0, &raw)
    }

    #[test]
    fn image_write_only_accepts_current_epoch_and_exact_operation() {
        let (_dir, mut backend) = test_backend();
        let range = BlockRangeRecord::new(1, 1);
        let old = backend.image.write_blocks(1, &[0x41; 4096]).unwrap();
        let plan = backend.image.write_blocks(1, &[0x42; 4096]).unwrap();
        let epochs = &backend.image.dirty_epochs[1..];
        assert!(image_write::good(range, 4096, &plan, epochs));
        assert!(!image_write::good(range, 4096, &old, epochs));
        let mut other = plan.clone();
        other.request_class = BlockVolumeRequestClass::Read;
        let mut phantom = plan.clone();
        phantom.flush_barrier_ref = plan.dirty_epoch_ref;
        for bad in [other, phantom] {
            assert!(!image_write::good(range, 4096, &bad, epochs));
        }
        assert!(!image_write::good(
            BlockRangeRecord::new(2, 1),
            4096,
            &plan,
            epochs
        ));
        assert!(!image_write::good(range, 4095, &plan, epochs));
        assert!(!image_write::good(range, 4096, &plan, &[]));
        assert!(!image_write::good(
            range,
            4096,
            &plan,
            &backend.image.dirty_epochs
        ));
    }
    #[test]
    fn image_write_cross_end_preserves_errno_bytes_and_no_fua() {
        let (_dir, mut b) = test_backend();
        let end = b.image.geometry.block_count;
        b.image.write_blocks(end - 1, &[0x6a; 4096]).unwrap();
        let epochs = b.image.dirty_epochs.len();
        let mut desc = make_io_desc(UBLK_IO_OP_WRITE, (end as u64 - 1) * 8, 16);
        desc.fua = true;
        assert_eq!(
            dispatch_io(&mut b, &desc, None, Some(&[0x5c; 8192]))
                .unwrap_err()
                .to_linux_errno(),
            libc::EINVAL
        );
        assert_eq!(b.image.dirty_epochs.len(), epochs);
        assert!(b.image.flush_barriers.is_empty());
        assert_eq!(
            b.image
                .read_blocks(BlockRangeRecord::new(end - 1, 1))
                .unwrap()
                .1
                .unwrap(),
            vec![0x6a; 4096]
        );
    }

    #[test]
    fn image_read_block_backend_preserves_a_core_refusal() {
        let (_dir, backend) = test_backend();
        let end = backend.image.geometry.block_count;
        let (plan, bytes) = backend
            .image
            .read_blocks(BlockRangeRecord::new(end - 1, 2))
            .unwrap();
        assert_eq!(
            plan.completion_class,
            BlockVolumeCompletionClass::RefusedOutOfBounds
        );
        assert!(bytes.is_none());
        let response =
            BlockVolumeStorageBackend::read_blocks(&backend.image, end - 1, 2, 4096).unwrap();
        assert_eq!(response.completion_class, plan.completion_class);
        assert!(response.payload.is_none());
    }

    #[test]
    fn image_read_malformed_or_refused_plans_never_supply_bytes() {
        use BlockVolumeCompletionClass::{RefusedOutOfBounds, RefusedPayloadMismatch};
        let (_dir, backend) = test_backend();
        let range = BlockRangeRecord::new(1, 1);
        let (mut plan, _) = backend.image.read_blocks(range).unwrap();
        for (want, planned, payload) in [
            (Some(4), 4, None),
            (Some(4), 4, Some(vec![0; 3])),
            (Some(4), 4, Some(vec![0; 5])),
            (Some(4), 3, Some(vec![0; 4])),
            (None, 4, Some(vec![0; 4])),
        ] {
            plan.payload_len = planned;
            let response = image_read::resolve(range, want, &plan, payload);
            assert_eq!(response.completion_class, RefusedPayloadMismatch);
            assert!(response.payload.is_none());
        }
        plan.payload_len = 4;
        for (op, target) in [
            (BlockVolumeRequestClass::Write, Some(range)),
            (
                BlockVolumeRequestClass::Read,
                Some(BlockRangeRecord::new(2, 1)),
            ),
            (BlockVolumeRequestClass::Read, None),
        ] {
            plan.request_class = op;
            plan.range = target;
            let response = image_read::resolve(range, Some(4), &plan, Some(vec![0x44; 4]));
            assert_eq!(response.completion_class, RefusedPayloadMismatch);
            assert!(response.payload.is_none());
        }
        plan.completion_class = RefusedOutOfBounds;
        let response = image_read::resolve(range, Some(4), &plan, Some(vec![1; 4]));
        assert_eq!(response.completion_class, RefusedOutOfBounds);
        assert!(response.payload.is_none());
    }

    #[test]
    fn image_read_truncated_backing_file_does_not_zero_the_destination() {
        let (dir, mut backend) = test_backend();
        let path = dir.path().join("ublk-backend-test.img");
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(127)
            .unwrap();
        let mut buf = [0xa6; 4096];
        let err = backend.read(0, &mut buf).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
        assert!(buf.iter().all(|&b| b == 0xa6));
    }

    #[test]
    fn image_read_sparse_last_block_is_not_the_first_block_beyond_end() {
        let (_dir, mut backend) = test_backend();
        let end = backend.image.geometry.block_count as u64 * 8;
        let mut buf = [0xa6; 4096];
        let last = make_io_desc(UBLK_IO_OP_READ, end - 8, 8);
        use tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::UblkIoDispatchResult::Completed;
        assert_eq!(
            dispatch_io(&mut backend, &last, Some(&mut buf), None).unwrap(),
            Completed { byte_count: 4096 }
        );
        assert!(buf.iter().all(|&b| b == 0));
        buf.fill(0xa6);
        let past = make_io_desc(UBLK_IO_OP_READ, end, 8);
        let result = dispatch_io(&mut backend, &past, Some(&mut buf), None);
        assert_eq!(
            (
                result
                    .map(|r| match r {
                        Completed { byte_count } => byte_count as i32,
                        other => other.to_ublk_result(),
                    })
                    .unwrap_or_else(|e| -e.to_linux_errno()),
                buf[0]
            ),
            (-libc::EINVAL, 0xa6)
        );
        assert!(buf.iter().all(|&b| b == 0xa6));
    }

    #[test]
    fn partial_replacement_accepts_only_disjoint_pending_survivors_before_the_new_epoch() {
        let (_dir, mut b) = test_backend();
        let range = BlockRangeRecord::new(1, 1);
        b.image.write_blocks(0, &[0x52; 3 * 4096]).unwrap();
        let start = b.image.dirty_epochs.len();
        let plan = b.image.write_zeroes(range).unwrap();
        let epochs = &b.image.dirty_epochs[start..];
        let check = |rows: &[_]| {
            image_range::check(
                BlockVolumeRequestClass::WriteZeroes,
                range,
                &plan,
                4096,
                &b.image.discard_intents,
                rows,
            )
        };
        assert_eq!(epochs.len(), 3);
        check(epochs).unwrap();
        for fault in 0..8 {
            let mut rows = epochs.to_vec();
            match fault {
                0 => rows[0].range = range,
                1 => rows[0].sealed_for_flush = true,
                2 => rows[0].invalidated_by_discard = true,
                3 => rows[0].dirty_bytes -= 1,
                4 => rows[0].epoch_id = rows[2].epoch_id,
                5 => rows.swap(0, 2),
                6 => {
                    rows[0].range = BlockRangeRecord::new(usize::MAX, 1);
                }
                _ => {
                    rows[0].range = BlockRangeRecord::new(0, 0);
                    rows[0].dirty_bytes = 0;
                }
            }
            assert_eq!(
                check(&rows).unwrap_err().raw_os_error(),
                Some(libc::EIO),
                "fault {fault}"
            );
        }
        // Both adapters must consume the same receipt: a partial replacement
        // must not be reported as a failure after it has already changed data.
        b.write(0, &[0x41; 3 * 4096]).unwrap();
        b.discard(4096, 4096).unwrap();
        b.flush().unwrap();
        let mut got = [0; 3 * 4096];
        assert_eq!(b.read(0, &mut got).unwrap(), got.len());
        assert_eq!(got[..4096], [0x41; 4096]);
        assert_eq!(got[4096..8192], [0; 4096]);
        assert_eq!(got[8192..], [0x41; 4096]);
    }

    #[test]
    fn image_range_incomplete_or_unrelated_acknowledgements_are_io_errors() {
        let (_dir, mut backend) = test_backend();
        let range = BlockRangeRecord::new(1, 1);
        let op = BlockVolumeRequestClass::WriteZeroes;
        let old = backend.image.write_zeroes(range).unwrap();
        let plan = backend.image.write_zeroes(range).unwrap();
        let intents = &backend.image.discard_intents[1..];
        let epochs = &backend.image.dirty_epochs[1..];
        let check = |p: &tidefs_block_volume_adapter_core::BlockVolumeRequestPlan| {
            image_range::check(op, range, p, 4096, intents, epochs)
        };
        assert!(check(&plan).is_ok());
        let mut mixed = plan.clone();
        mixed.dirty_epoch_ref = old.dirty_epoch_ref;
        let mut wrong_op = plan.clone();
        wrong_op.request_class = BlockVolumeRequestClass::Discard;
        let mut wrong_range = plan.clone();
        wrong_range.range = Some(BlockRangeRecord::new(0, 1));
        for bad in [old, mixed, wrong_op, wrong_range] {
            assert_eq!(check(&bad).unwrap_err().raw_os_error(), Some(libc::EIO));
        }
        for (i, e) in [
            (intents, &epochs[..0]),
            (&backend.image.discard_intents[..], epochs),
            (&intents[..0], epochs),
        ] {
            assert_eq!(
                image_range::check(op, range, &plan, 4096, i, e)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EIO)
            );
        }
        let mut wrong = epochs.to_vec();
        wrong[0].dirty_bytes -= 1;
        assert_eq!(
            image_range::check(op, range, &plan, 4096, intents, &wrong)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EIO)
        );
    }

    #[test]
    fn image_range_dispatch_preserves_disabled_discard() {
        let (_dir, mut backend) = test_backend();
        backend.image.geometry.discard_granularity_blocks = 0;
        backend.image.write_blocks(0, &[0x71; 4096]).unwrap();
        let desc = make_io_desc(UBLK_IO_OP_DISCARD, 0, 8);
        let reply = dispatch_io(&mut backend, &desc, None, None)
            .map(|r| r.to_ublk_result())
            .unwrap_or_else(|e| -e.to_linux_errno());
        assert_eq!(
            backend
                .image
                .read_blocks(BlockRangeRecord::new(0, 1))
                .unwrap()
                .1
                .unwrap(),
            vec![0x71; 4096]
        );
        assert_eq!(reply, -libc::EOPNOTSUPP);
    }

    #[test]
    fn image_range_zeroes_does_not_acknowledge_a_range_crossing_the_end() {
        let (_dir, mut backend) = test_backend();
        let end = backend.image.geometry.block_count;
        backend.image.write_blocks(end - 1, &[0x71; 4096]).unwrap();
        let result = BlockVolumeStorageBackend::write_zeroes(&mut backend.image, end - 1, 2, 4096);
        assert_eq!(
            backend
                .image
                .read_blocks(BlockRangeRecord::new(end - 1, 1))
                .unwrap()
                .1
                .unwrap(),
            vec![0x71; 4096]
        );
        assert!(result.is_err());
        assert!(backend.image.discard_intents.is_empty());
    }

    #[test]
    fn image_range_zeroes_records_the_exact_range_for_both_adapters() {
        for byte_adapter in [false, true] {
            let (_dir, mut b) = test_backend();
            b.image.write_blocks(0, &[0x79; 12288]).unwrap();
            if byte_adapter {
                b.write_zeroes(4096, 4096).unwrap();
            } else {
                BlockVolumeStorageBackend::write_zeroes(&mut b.image, 1, 1, 4096).unwrap();
            }
            let bytes = b
                .image
                .read_blocks(BlockRangeRecord::new(0, 3))
                .unwrap()
                .1
                .unwrap();
            assert_eq!(
                (&bytes[..4096], &bytes[4096..8192], &bytes[8192..]),
                (&[0x79; 4096][..], &[0; 4096][..], &[0x79; 4096][..])
            );
            assert_eq!(
                b.image
                    .discard_intents
                    .iter()
                    .map(|i| i.range)
                    .collect::<Vec<_>>(),
                [BlockRangeRecord::new(1, 1)]
            );
        }
    }

    #[test]
    fn typed_barrier_file_access_is_checked_before_flushing() {
        let (dir, mut writable) = test_backend();
        let path = dir.path().join("ublk-backend-test.img");
        // A clean image syncs without creating a receipt. Write a real block
        // so the barrier must cover a specific outstanding dirty epoch.
        assert_eq!(writable.write(0, &[0x5a; 4096]).unwrap(), 4096);
        let dirty = writable.image.dirty_epochs[0].epoch_id;
        assert!(!writable.image.dirty_epochs[0].sealed_for_flush);
        let mut barrier = make_io_desc(UBLK_IO_OP_WRITE, 0, 0);
        barrier.fua = true;
        assert_eq!(
            dispatch_io(&mut writable, &barrier, None, None)
                .unwrap()
                .to_ublk_result(),
            0
        );
        assert_eq!(writable.image.flush_barriers.len(), 1);
        assert_eq!(writable.image.flush_barriers[0].covered_epoch_ids, [dirty]);
        assert!(writable.image.dirty_epochs[0].sealed_for_flush);
        let geometry = writable.image.geometry;
        drop(writable);
        let mut read_only = UblkIoFileImageBackend::new(
            BlockVolumeFileImage::reopen_read_only(&path, geometry).unwrap(),
        );
        assert_eq!(
            dispatch_io(&mut read_only, &barrier, None, None)
                .unwrap_err()
                .to_linux_errno(),
            libc::EBADF
        );
        assert!(read_only.image.flush_barriers.is_empty());
        // Unlike a write barrier, a plain flush goes through the image mode guard.
        assert_eq!(
            dispatch_io(
                &mut read_only,
                &make_io_desc(UBLK_IO_OP_FLUSH, 0, 0),
                None,
                None
            )
            .unwrap_err()
            .to_linux_errno(),
            libc::EROFS
        );
        assert!(read_only.image.flush_barriers.is_empty());
    }

    #[test]
    fn ublk_io_backend_read_roundtrip_through_dispatch_io() {
        let (_dir, mut backend) = test_backend();
        // Write some data first through the wrapped image
        let write_data = [0x42u8; 4096];
        backend
            .image
            .write_blocks(1, &write_data)
            .expect("write block 1");

        // Read through dispatch_io using the UblkIoBackend impl
        let mut buf = [0u8; 4096];
        let desc = make_io_desc(UBLK_IO_OP_READ, 8, 8); // sector 8 = block 1 (4096/512=8)
        let result =
            dispatch_io(&mut backend, &desc, Some(&mut buf), None).expect("dispatch_io read");
        assert!(matches!(result, tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::UblkIoDispatchResult::Completed { byte_count: 4096 }));
        assert_eq!(&buf[..], &write_data[..]);
    }

    #[test]
    fn ublk_io_backend_write_through_dispatch_io() {
        let (_dir, mut backend) = test_backend();
        let data = [0xABu8; 4096];
        let desc = make_io_desc(UBLK_IO_OP_WRITE, 16, 8); // sector 16 = block 2
        let result =
            dispatch_io(&mut backend, &desc, None, Some(&data)).expect("dispatch_io write");
        assert!(matches!(result, tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::UblkIoDispatchResult::Completed { byte_count: 4096 }));

        // Verify with direct read on wrapped image
        let (_, payload) = backend
            .image
            .read_blocks(BlockRangeRecord::new(2, 1))
            .expect("read back");
        assert_eq!(payload.unwrap(), data.to_vec());
    }

    #[test]
    fn ublk_io_backend_flush_through_dispatch_io() {
        let (_dir, mut backend) = test_backend();
        let desc = make_io_desc(UBLK_IO_OP_FLUSH, 0, 0);
        let result = dispatch_io(&mut backend, &desc, None, None).expect("dispatch_io flush");
        assert!(matches!(result, tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::UblkIoDispatchResult::Completed { byte_count: 0 }));
    }

    #[test]
    fn ublk_io_backend_discard_through_dispatch_io() {
        let (_dir, mut backend) = test_backend();
        let desc = make_io_desc(UBLK_IO_OP_DISCARD, 32, 8); // sector 32 = block 4
        let result = dispatch_io(&mut backend, &desc, None, None).expect("dispatch_io discard");
        assert!(matches!(result, tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::UblkIoDispatchResult::Completed { byte_count: 0 }));
    }

    #[test]
    fn ublk_io_backend_write_zeroes_through_dispatch_io() {
        let (_dir, mut backend) = test_backend();
        // Pre-fill with non-zero data through the wrapped image
        backend
            .image
            .write_blocks(5, &[0xFFu8; 4096])
            .expect("write block 5");

        let desc = make_io_desc(UBLK_IO_OP_WRITE_ZEROES, 40, 8); // sector 40 = block 5
        let result =
            dispatch_io(&mut backend, &desc, None, None).expect("dispatch_io write_zeroes");
        assert!(matches!(result, tidefs_block_volume_adapter_ublk_control_runtime::ublk_io::UblkIoDispatchResult::Completed { byte_count: 0 }));

        // Verify zeroed through the wrapped image
        let (_, payload) = backend
            .image
            .read_blocks(BlockRangeRecord::new(5, 1))
            .expect("read back");
        assert_eq!(payload.unwrap(), vec![0u8; 4096]);
    }

    #[test]
    fn ublk_io_backend_misaligned_read_refused() {
        let (_dir, mut backend) = test_backend();
        let mut buf = [0u8; 511]; // not block-aligned
        let result = backend.read(0, &mut buf);
        assert!(result.is_err());
    }

    #[test]
    fn ublk_io_backend_misaligned_write_refused() {
        let (_dir, mut backend) = test_backend();
        let data = [0u8; 511]; // not block-aligned
        let result = backend.write(1, &data);
        assert!(result.is_err());
    }
}
