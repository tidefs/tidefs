// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{
    ContentLayout, ContentManifestObject, DatasetId, DirectManifestCacheReport, FileSystemError,
    FilesystemObjectKeyspace, InodeId, OpenFileRead, OpenFileReadCharge, OpenReadView, OpenReadViews,
    PoolDatasetOwner, SharedPoolDatasetOwner,
};
use crate::content::hosted_read::{self, Chunk};
use crate::content::FileContentIdentity;
use crate::write_buffer::DirtyReadPlan;
use std::io::{self, Write};
use std::ops::Range;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, TryLockError, Weak};
use std::time::{Duration, Instant};
use tidefs_cache_core::BudgetCategory;
use tidefs_local_object_store::worker_budget::{Computation, ComputeOutcome, DecodeReturn};
use tidefs_local_object_store::host_io::{HostIo, Image, ProjectedRead, ReadBacking, ReadProjection, ReadWindow};
use tidefs_local_object_store::pool::{HostedMemberPost, HostedMemberRead, HostedMemberRecord, HostedReadStamp};
use tidefs_local_object_store::{IntegrityDigest64, ObjectKey, StoreError};
use tidefs_types_vfs_core::Errno;

/// An immutable interval already admitted by its owning layer. No
/// borrowed handle, mutable cache entry, or renewed member authority.
#[derive(Clone)]
enum Source {
    Dirty(tidefs_vfs_engine::WriteImage, Range<usize>),
    Cached(Arc<dyn ReadBacking>, Range<usize>),
    Record(Arc<VerifiedRecord>, Range<usize>),
}

impl ReadBacking for Source {
    fn window(&self) -> io::Result<ReadWindow<'_>> {
        match self {
            Self::Dirty(input, range) => {
                let image = input.backing::<tidefs_local_object_store::host_io::RetainedInput>()
                    .ok_or_else(|| io::Error::other("missing accepted input"))?;
                ReadWindow::entire(image.image()).restrict(range.clone())
            }
            Self::Cached(source, range) => source.window()?.restrict(range.clone()),
            Self::Record(record, range) => record.window()?.restrict(range.clone()),
        }
    }
}

/// A bounded admission decision, before the caller parks a FUSE reply.
pub enum HostedReadPost {
    Pending(HostedRead),
    Eof,
    Busy,
    Unsupported,
}

/// A pending step can switch descriptors or temporarily have none.
/// Every other outcome retires this continuation.
pub enum HostedReadPoll {
    Pending,
    Ready(HostedReadData),
    /// The exact representation would not fit the hosted path. Only the
    /// guarded compatibility reader may retry it, without partial data.
    Replan,
    /// The captured view or indexed birth changed. Rebind the hosted path.
    Stale,
    Cancelled,
}

/// Verified bytes for the captured file size, not a current cache admission.
pub struct HostedReadData {
    backing: Data,
    size: u64,
    cache: Option<CacheWitness>,
}

// The caller's bytes linearized at verified acceptance. Cache publication is
// a separate decision and can be refused after timestamp admission parks.
struct CacheWitness {
    view: ViewBinding,
    manifest: Option<HostedReadStamp>,
    rows: RangeRows,
}

impl CacheWitness {
    fn current(&self) -> Result<bool, Errno> {
        if !self.view.current()? { return Ok(false); }
        if let Some(stamp) = &self.manifest {
            if !self.view.matches(stamp)? { return Ok(false); }
        }
        for row in self.rows.iter() {
            let Some(stamp) = &row.stamp else { return Ok(false); };
            if !self.view.matches(stamp)? { return Ok(false); }
        }
        Ok(true)
    }
}

enum Data {
    Owned(Assembly),
    Window(ProjectedRead),
    Image(Arc<VerifiedRecord>, Range<usize>),
    Composite { bytes: Vec<u8>, _charge: ReadScratch },
}

/// A clean index can keep an already resident interval without copying the
/// record, its stamps or its payload. The original memory and descriptor
/// stay paid after the last open view has gone. This is not a cache grant.
pub struct ResidentInterval {
    record: Arc<VerifiedRecord>,
    start: u32,
    end: u32,
}

impl ResidentInterval {
    fn range(&self) -> Range<usize> { self.start as usize..self.end as usize }
    pub fn bytes(&self) -> &[u8] { &self.record.bytes()[self.range()] }
    pub fn backing_bytes(&self) -> usize {
        match &self.record.body {
            RecordBody::Raw(record) => record.image_len(),
            RecordBody::Decoded { image, .. } => image.len(),
        }
    }
}

impl ReadBacking for ResidentInterval {
    fn window(&self) -> io::Result<ReadWindow<'_>> { self.record.window()?.restrict(self.range()) }
}

impl HostedReadData {
    pub fn bytes(&self) -> &[u8] {
        match &self.backing {
            Data::Owned(reply) => &reply.bytes,
            Data::Window(read) => read.bytes(),
            Data::Image(image, slice) => &image.bytes()[slice.clone()],
            Data::Composite { bytes, .. } => bytes,
        }
    }

    /// Never extend a returning-only loan into a resident. Only share a
    /// debit with the exact owning ledger, dataset and cache category.
    pub fn resident_for(&self, ledger: &tidefs_cache_core::Governor, dataset: tidefs_cache_core::BudgetPartitionKey)
        -> Option<ResidentInterval>
    {
        let Data::Image(record, range) = &self.backing else { return None; };
        let RecordSpace::Resident { _cache: charge, .. } = &record._charge else { return None; };
        if charge.credit.partition != Some(dataset) || charge.credit.category != BudgetCategory::DataCache
            || !charge.governor.same_ledger(ledger) || range.is_empty() || range.end > record.bytes().len()
        { return None; }
        Some(ResidentInterval { record: Arc::clone(record), start: range.start.try_into().ok()?, end: range.end.try_into().ok()? })
    }

    pub fn visible_size(&self) -> u64 { self.size }

    /// False for a snapshot of accepted, still-mutable file state. Do not
    /// put these bytes into a clean page cache, even with an old fill ticket.
    pub fn cacheable(&self) -> bool {
        self.cache.as_ref().is_some_and(|cache| cache.current().unwrap_or(false))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReadKey {
    key: ObjectKey,
    expected: Option<(u64, u64)>,
    checksum: Option<IntegrityDigest64>,
}

impl ReadKey {
    fn chunk(chunk: &Chunk) -> Self {
        Self { key: chunk.key, expected: Some(chunk.expected), checksum: Some(chunk.checksum()) }
    }
}

use tidefs_local_object_store::host_io::{ReadResultSpace, ReadScratch};

// Limit the actual frame descriptors, not just entries in the index.
// A process may host several views/imports, all sharing this ceiling.
const MAX_RESIDENT_FRAME_FDS: usize = 2 * 2 * super::HOSTED_READ_VIEWS_PER_TIER;
static RESIDENT_FRAME_FDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct ResidentFrameFd;

impl ResidentFrameFd {
    fn acquire() -> Option<Self> {
        RESIDENT_FRAME_FDS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < MAX_RESIDENT_FRAME_FDS).then_some(n + 1)
        }).ok()?;
        Some(Self)
    }
}

impl Drop for ResidentFrameFd {
    fn drop(&mut self) { RESIDENT_FRAME_FDS.fetch_sub(1, Ordering::Relaxed); }
}

enum RecordSpace {
    Resident { _cache: OpenFileReadCharge, _fd: ResidentFrameFd },
    Returning { _space: ReadResultSpace, _decoded: Option<ReadScratch> },
}

struct VerifiedRecord {
    key: ReadKey,
    body: RecordBody,
    // A checked full-file slice, relative to the verified payload. This
    // is either an inline record or the sole leaf of a paired manifest.
    whole_file: Option<Range<usize>>,
    // Kept with the actual image, including a reply which outlives eviction.
    _charge: RecordSpace,
}

enum RecordBody {
    Raw(HostedMemberRecord),
    Decoded { stamp: HostedReadStamp, image: Image },
}

impl VerifiedRecord {
    fn bytes(&self) -> &[u8] {
        match &self.body {
            RecordBody::Raw(record) => record.bytes(),
            RecordBody::Decoded { image, .. } => image,
        }
    }

    fn stamp(&self) -> &HostedReadStamp {
        match &self.body {
            RecordBody::Raw(record) => record.stamp(),
            RecordBody::Decoded { stamp, .. } => stamp,
        }
    }

    fn window(&self) -> io::Result<ReadWindow<'_>> {
        match &self.body {
            RecordBody::Raw(record) => record.payload_window(),
            RecordBody::Decoded { image, .. } => Ok(ReadWindow::entire(image)),
        }
    }

    fn slice(&self, inode: InodeId, chunk: &Chunk) -> Result<Range<usize>, Errno> {
        if self.key != ReadKey::chunk(chunk) { return Err(Errno::EIO); }
        match &self.body {
            RecordBody::Raw(record) => match chunk.inspect(inode, record).map_err(|_| Errno::EIO)? {
                hosted_read::InspectedChunk::Plain(range) => Ok(range),
                hosted_read::InspectedChunk::Lz4(_) => Err(Errno::EIO),
            },
            RecordBody::Decoded { image, .. } if image.len() == chunk.len() => Ok(chunk.decoded_range()),
            RecordBody::Decoded { .. } => Err(Errno::EIO),
        }
    }
}

#[derive(Default)]
pub(super) struct ReadCache {
    manifest: Option<HostedManifest>,
    frames: [Option<Arc<VerifiedRecord>>; 2],
    flights: [Weak<Flight>; 2],
}

struct HostedManifest {
    stamp: HostedReadStamp,
    manifest: ContentManifestObject,
    charge: OpenFileReadCharge,
    stats: Arc<Mutex<DirectManifestCacheReport>>,
}

impl Drop for HostedManifest {
    fn drop(&mut self) {
        let dataset = self.charge.credit.partition.expect("dataset manifest credit");
        self.stats.lock().unwrap().record(dataset.as_bytes(), |stats| {
            stats.retained_entries -= 1;
            stats.retained_bytes -= self.charge.credit.size;
        });
    }
}

// The first continuation polls the host port. Joiners poll one sticky wake
// belonging to this flight, never the reusable host port. One cancelled reply
// cannot drain the wake, cancel peers, or return the physical pin early.
struct Flight {
    key: ReadKey,
    state: Mutex<FlightState>,
}

#[derive(Default)]
struct FlightState {
    draining: bool,
    wake: Option<Arc<std::fs::File>>,
    subscribers: Vec<Weak<Mutex<Instant>>>,
    result: Option<Result<Arc<VerifiedRecord>, Errno>>,
}

impl Flight {
    fn finished(&self) -> bool {
        self.state.lock().unwrap().result.is_some()
    }

    fn finish(&self, result: Result<Arc<VerifiedRecord>, Errno>) {
        let mut state = self.state.lock().unwrap();
        if state.result.is_some() { return; }
        state.result = Some(result);
        if let Some(fd) = &state.wake {
            let mut fd = fd.as_ref();
            // Exactly one 8-byte write to a live, empty nonblocking eventfd.
            loop {
                match fd.write(&1u64.to_ne_bytes()) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    _ => break,
                }
            }
        }
    }

    fn latest_subscriber(state: &mut FlightState, now: Instant) -> Option<Instant> {
        let mut latest = None::<Instant>;
        state.subscribers.retain(|subscriber| {
            let Some(subscriber) = subscriber.upgrade() else { return false; };
            let deadline = *subscriber.lock().unwrap();
            if deadline <= now { return false; }
            latest = Some(latest.map_or(deadline, |old| old.max(deadline)));
            true
        });
        latest
    }

    fn subscriber_deadline(&self, now: Instant) -> Option<Instant> {
        Self::latest_subscriber(&mut self.state.lock().unwrap(), now)
    }

    /// Close admission and test reply interest under the same lock.
    fn cancel_if_alone(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if Self::latest_subscriber(&mut state, Instant::now()).is_some() { return false; }
        state.draining = true;
        true
    }

    fn join(self: &Arc<Self>, deadline: Instant) -> Result<Phase, Errno> {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        Self::latest_subscriber(&mut state, now);
        if state.draining || deadline <= now || state.subscribers.len() >= 32 { return Err(Errno::EAGAIN); }
        let wake = if let Some(wake) = &state.wake {
            Arc::clone(wake)
        } else {
            use rustix::event::{eventfd, EventfdFlags};
            let fd = eventfd(u32::from(state.result.is_some()), EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
                .map_err(|_| Errno::EAGAIN)?;
            let wake = Arc::new(std::fs::File::from(fd));
            state.wake = Some(Arc::clone(&wake));
            wake
        };
        let subscriber = Arc::new(Mutex::new(deadline));
        state.subscribers.push(Arc::downgrade(&subscriber));
        Ok(Phase::Join { flight: Arc::clone(self), wake, subscriber })
    }
}

type Decoded = Result<Arc<VerifiedRecord>, Errno>;

// A compressed return may need both resources while the verified frame
// is still alive. The same flight owns them from before the member post.
struct CodecCredit {
    output: ReadScratch,
    completion: DecodeReturn,
}

struct Driver {
    codec: Option<CodecCredit>,
    decoding: Option<Computation<Decoded>>,
    flight: Arc<Flight>,
    space: Option<ReadResultSpace>,
    member: HostedMemberRead,
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.flight.finish(Err(Errno::EIO));
    }
}

enum Phase {
    Drive(Driver),
    Rejoin(Driver, Arc<VerifiedRecord>),
    RetryRecord(ReadKey),
    RetryAccept(Arc<VerifiedRecord>),
    Deliver(Data),
    Projection(ReadProjection<Source>),
    Join { flight: Arc<Flight>, wake: Arc<std::fs::File>, subscriber: Arc<Mutex<Instant>> },
}

// The VFS validates handle generation independently. The cache binds only
// the inode view; any validated handle for that view can share it.
#[derive(Clone)]
struct ViewBinding {
    registry: Arc<Mutex<OpenReadViews>>,
    slot: Option<usize>,
    dataset: [u8; 16],
    binding: (u64, u64),
    view: Arc<OpenFileRead>,
}

impl ViewBinding {
    // Admission and cache publication require a fresh source. Completing
    // a verified record needs the same file incarnation and exact birth
    // checks, not permission to start another lookup on its old source.
    fn current(&self) -> Result<bool, Errno> {
        Ok(self.view.source.hosted_generation_current() && self.selected()?)
    }

    fn selected(&self) -> Result<bool, Errno> {
        let Some(slot) = self.slot else { return Ok(true); };
        let registry = self.registry.try_lock().map_err(lock_errno)?;
        Ok(registry[slot].as_ref()
            .is_some_and(|entry| entry.dataset == self.dataset && Arc::ptr_eq(&entry.read, &self.view)))
    }

    fn matches(&self, stamp: &HostedReadStamp) -> Result<bool, Errno> {
        self.view.source.hosted_matches(stamp).map_err(store_errno)
    }

    fn charge(&self, category: BudgetCategory, bytes: u64) -> Option<OpenFileReadCharge> {
        let resident = self.view.charge.cached()?;
        let governor = &resident.governor;
        let partition = resident.credit.partition.expect("dataset view credit");
        let credit = governor.admit_for_partition(partition, category, bytes).ok()?;
        Some(OpenFileReadCharge { governor: governor.clone(), credit })
    }
}

/// A request-local continuation, with no mutable Pool borrow or kernel buffer.
#[must_use = "collect the exact host read before dropping a live continuation"]
pub struct HostedRead(Request);

enum Request {
    View(ResolvingRead),
    // No physical dependency. Only the original binding and deadline can
    // authorize this snapshot. Never consult a new cache row on retry.
    Snapshot { work: Snapshot, binding: (u64, u64), size: u64, deadline: Instant, cancelled: bool },
}

enum Snapshot {
    Waiting(HostIo, Source),
    Issued(ReadProjection<Source>),
}

impl HostedRead {
    /// A derived hit already selected by the caller's cache coherency cut.
    /// It cannot certify file size or supply a second clean fill.
    pub fn from_cache(host: &HostIo, binding: (u64, u64), source: Arc<dyn ReadBacking>, range: Range<usize>)
        -> Result<Self, Errno>
    {
        Self::snapshot(host, binding, 0, Source::Cached(source, range))
    }

    fn snapshot(host: &HostIo, binding: (u64, u64), size: u64, source: Source) -> Result<Self, Errno> {
        let work = match host.project(source.clone()).map_err(|_| Errno::EIO)? {
            Some(issued) => Snapshot::Issued(issued),
            None => Snapshot::Waiting(host.clone(), source),
        };
        Ok(Self::captured(binding, size, work))
    }

    fn captured(binding: (u64, u64), size: u64, work: Snapshot) -> Self {
        Self(Request::Snapshot { work, binding, size, deadline: Instant::now() + Duration::from_secs(30), cancelled: false })
    }

    pub fn readiness(&self) -> Option<BorrowedFd<'_>> {
        match &self.0 {
            Request::View(read) => read.readiness(),
            Request::Snapshot { work: Snapshot::Issued(job), .. } => Some(job.readiness()),
            Request::Snapshot { .. } => None,
        }
    }

    pub fn set_deadline(&mut self, until: Instant) {
        match &mut self.0 {
            Request::View(read) => read.set_deadline(until),
            Request::Snapshot { deadline, .. } => *deadline = until,
        }
    }

    pub fn shared_deadline(&self, now: Instant) -> Option<Instant> {
        match &self.0 {
            Request::View(read) => read.shared_deadline(now),
            Request::Snapshot { .. } => None,
        }
    }

    pub fn cancel(&mut self) {
        match &mut self.0 {
            Request::View(read) => read.cancel(),
            Request::Snapshot { cancelled, .. } => *cancelled = true,
        }
    }

    pub fn expire(self) {
        match self.0 {
            Request::View(read) => read.expire(),
            Request::Snapshot { work: Snapshot::Issued(job), .. } => job.expire(),
            Request::Snapshot { .. } => (),
        }
    }

    pub fn collect(&mut self, current: Option<(u64, u64)>) -> Result<HostedReadPoll, Errno> {
        match &mut self.0 {
            Request::View(read) => read.collect(current),
            Request::Snapshot { work, binding, size, deadline, cancelled } => {
                *cancelled |= current != Some(*binding) || Instant::now() >= *deadline;
                match work {
                    Snapshot::Waiting(host, source) => {
                        if *cancelled { return Ok(HostedReadPoll::Cancelled); }
                        if let Some(job) = host.project(source.clone()).map_err(|_| Errno::EIO)? {
                            *work = Snapshot::Issued(job);
                        }
                        Ok(HostedReadPoll::Pending)
                    }
                    Snapshot::Issued(job) => {
                        let Some(image) = job.poll().map_err(|_| Errno::EIO)? else { return Ok(HostedReadPoll::Pending); };
                        if *cancelled || Instant::now() >= *deadline { return Ok(HostedReadPoll::Cancelled); }
                        Ok(HostedReadPoll::Ready(HostedReadData { backing: Data::Window(image), size: *size, cache: None }))
                    }
                }
            }
        }
    }
}

struct ResolvingRead {
    phase: Option<Phase>,
    view: ViewBinding,
    host: HostIo,
    stats: Arc<Mutex<DirectManifestCacheReport>>,
    offset: u64,
    len: usize,
    next: usize,
    member_issued: bool,
    manifest_stamp: Option<HostedReadStamp>,
    rows: RangeRows,
    output: Option<Assembly>,
    composite: Option<Composite>,
    dirty_owner: Option<SharedPoolDatasetOwner>,
    size: u64,
    cancelled: bool,
    deadline: Instant,
}

struct Assembly {
    bytes: Vec<u8>,
    _charge: ReadScratch,
}

struct Row {
    chunk: Chunk,
    stamp: Option<HostedReadStamp>,
}

// A plain one-frame request needs no queue allocation. A request crossing
// many small records prepays the bound from its authenticated grain and the
// requested range, never the number of records in the whole file.
#[derive(Default)]
struct RangeRows {
    head: [Option<Row>; 2],
    rest: Vec<Row>,
    credit: Option<ReadScratch>,
    failure: Option<Errno>,
}

impl RangeRows {
    fn add(&mut self, host: &HostIo, chunk: Chunk, limit: usize) -> bool {
        if chunk.expected.0 == 0 { return false; }
        let row = Row { chunk, stamp: None };
        if let Some(slot) = self.head.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(row);
            return true;
        }
        let bound = limit.saturating_sub(self.head.len());
        if self.rest.len() >= bound {
            self.failure = Some(Errno::EIO);
            return false;
        }
        if self.credit.is_none() {
            let charge = (bound * std::mem::size_of::<Row>()) as u64;
            let Some(credit) = host.reserve_read_scratch(charge) else {
                self.failure = Some(Errno::EAGAIN);
                return false;
            };
            if self.rest.try_reserve_exact(bound).is_err() {
                self.failure = Some(Errno::ENOMEM);
                return false;
            }
            self.credit = Some(credit);
        }
        self.rest.push(row);
        true
    }

    fn finish(self, supported: bool) -> Result<Option<Self>, Errno> {
        if let Some(errno) = self.failure { return Err(errno); }
        Ok(supported.then_some(self))
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut Row> {
        if index < self.head.len() { return self.head[index].as_mut(); }
        self.rest.get_mut(index - self.head.len())
    }

    fn iter(&self) -> impl Iterator<Item = &Row> {
        self.head.iter().flatten().chain(&self.rest)
    }
}

struct Composite {
    plan: DirtyReadPlan,
    base_len: usize,
    bytes: Vec<u8>,
    charge: ReadScratch,
    _work_charge: ReadScratch,
}

impl Composite {
    fn clean(&mut self, output: Range<usize>, src: &[u8]) {
        let bytes = &mut self.bytes;
        let start = output.start;
        self.plan.gaps(output, |gap| {
            bytes[gap.clone()].copy_from_slice(&src[gap.start - start..gap.end - start]);
        });
    }

    fn finish(self) -> Data {
        Data::Composite { bytes: self.bytes, _charge: self.charge }
    }
}

fn lock_errno<T>(error: TryLockError<T>) -> Errno {
    match error {
        TryLockError::WouldBlock => Errno::EAGAIN,
        TryLockError::Poisoned(_) => Errno::EIO,
    }
}

fn store_errno(err: StoreError) -> Errno {
    if matches!(&err, StoreError::Io { source, .. } if source.kind() == io::ErrorKind::WouldBlock) {
        return Errno::EAGAIN;
    }
    super::vfs_engine_impl::map_errno(&FileSystemError::from(err))
}

impl SharedPoolDatasetOwner {
    fn hosted_view(&self, inode: InodeId) -> Result<Option<(usize, Arc<OpenFileRead>)>, Errno> {
        let registry = self.open_file_reads.try_lock().map_err(lock_errno)?;
        Ok(self.hosted_open_read_slots().find_map(|slot| {
            let entry = registry[slot].as_ref()?;
            (entry.dataset == self.dataset && entry.read.file.inode == inode
                && entry.read.source.hosted_generation_current())
                .then(|| (slot, Arc::clone(&entry.read)))
        }))
    }

    fn hosted_member_file(owner: &PoolDatasetOwner, record: &super::InodeRecord) -> bool {
        if Self::plain_member_file(owner, record) { return true; }
        cfg!(feature = "data-policy") && record.kind() == super::NodeKind::File
            && owner.filesystem.content_compression_policy.algorithm == super::ContentCompressionAlgorithm::Lz4
            && !owner.filesystem.dedup_enabled
            && !owner.filesystem.state.corrupted_inodes.contains(&record.inode_id)
    }

    fn resident_identity(owner: &PoolDatasetOwner, inode: InodeId) -> Option<FileContentIdentity> {
        // A hosted miss cannot become an inode media lookup while holding
        // the owner. OPEN may have already populated the resident cache.
        let project = |record: &super::InodeRecord| Self::hosted_member_file(owner, record)
            .then(|| FileContentIdentity::from(record));
        match owner.filesystem.inode_cache.borrow_mut().get(inode) {
            Some(cached) => project(&cached.inode),
            None => owner.filesystem.state.inodes.get(&inode).and_then(project),
        }
    }

    fn resident_file(owner: &PoolDatasetOwner, inode: InodeId)
        -> Result<Option<(FileContentIdentity, tidefs_local_object_store::pool::DetachedMemberSource)>, Errno>
    {
        let Some(file) = Self::resident_identity(owner, inode) else { return Ok(None); };
        let pool = owner.store.pool();
        let Some(source) = pool.hosted_member_source().map_err(store_errno)? else {
            // A temporarily hidden predecessor is not a request for a
            // second synchronous read under the publication turn.
            return if pool.host_selector_busy() { Err(Errno::EAGAIN) } else { Ok(None) };
        };
        Ok(Some((file, source)))
    }

    fn transient_read(weight: u64, host: &HostIo) -> Option<super::ViewFunding> {
        Some(super::ViewFunding::Transient { _bytes: host.reserve_read_scratch(weight)? })
    }

    fn install_hosted_view(
        &self, owner: &PoolDatasetOwner, inode: InodeId, demand: Option<&HostIo>,
    ) -> Result<Option<(Option<usize>, Arc<OpenFileRead>)>, Errno> {
        if owner.store.publication_requires_reopen() { return Err(Errno::EIO); }
        if owner.has_read_only_projection(inode) { return Ok(None); }
        if let Some((slot, view)) = self.hosted_view(inode)? { return Ok(Some((Some(slot), view))); }
        if owner.has_buffered_file_state(inode) || owner.inode_has_pending_sync_work(inode) { return Ok(None); }
        let Some((file, source)) = Self::resident_file(owner, inode)? else { return Ok(None); };
        let mut registry = self.open_file_reads.try_lock().map_err(lock_errno)?;
        let slots = &mut registry[self.hosted_open_read_slots()];
        let index = if let Some(index) = slots.iter().position(Option::is_none) {
            index
        } else {
            if demand.is_none() { return Ok(None); }
            let index = slots.iter().position(|slot| {
                let entry = slot.as_ref().expect("full hosted registry");
                // No other reader can clone an idle entry under this lock.
                if Arc::strong_count(&entry.read) != 1 { return false; }
                !entry.read.source.hosted_generation_current()
                    || !entry.read.hosted_recent.swap(false, Ordering::Relaxed)
            });
            index.or_else(|| slots.iter().position(|slot| slot.as_ref()
                .is_some_and(|entry| Arc::strong_count(&entry.read) == 1))).ok_or(Errno::EAGAIN)?
        };
        let victim = slots[index].take();
        drop(registry);
        drop(victim);
        // The owner excludes a second installer, including while charging.
        let view = self.fund_open_read(file, source, |weight| {
            self.cache_open_read(weight).or_else(|| Self::transient_read(weight, demand?))
        }).ok_or(Errno::EAGAIN)?;
        // Disabled or full retention cannot strand an ordinary READ. Never
        // publish transient funding to another request or skip revalidation.
        if view.charge.cached().is_none() { return Ok(Some((None, view))); }
        let mut registry = self.open_file_reads.lock().unwrap();
        let slot = self.hosted_open_read_slots().start + index;
        registry[slot] = Some(OpenReadView { dataset: self.dataset, bindings: [None; 2], read: Arc::clone(&view) });
        Ok(Some((Some(slot), view)))
    }

    /// OPEN opportunistically fills an empty slot, without evicting a view
    /// that has seen real demand. Multiple handles do not need multiple slots.
    pub fn register_hosted_read(&self, inode: InodeId, _binding: (u64, u64)) {
        if self.supports_open_read() {
            if let Some(owner) = self.try_borrow_mut() {
                let _ = self.install_hosted_view(&owner, inode, None);
            }
        }
    }

    /// A captured hit linearizes when its charged immutable window is
    /// borrowed, but a later loss of authority must still suppress delivery.
    pub fn check_hosted_reply(&self) -> Result<(), Errno> {
        self.try_borrow_checked()?.owner.ensure_mounted_fence("deliver hosted read")
            .map_err(|error| super::vfs_engine_impl::map_errno(&error))
    }

    /// Empty intervals need no host credit. Every qualified, nonempty
    /// read enters one continuation. A reply is not a cache grant.
    pub fn post_hosted_read(
        &self, host: &HostIo, inode: InodeId, binding: (u64, u64), offset: u64, len: usize,
    ) -> Result<HostedReadPost, Errno> {
        use HostedReadPost::*;
        if host.lost() { return Err(Errno::EIO); }
        if !self.supports_open_read() || len > 1024 * 1024 { return Ok(Unsupported); }
        let result = (|| {
            let (slot, view) = match self.hosted_view(inode)? {
                Some((slot, view)) => (Some(slot), view),
                None => {
                    let owner = match self.try_borrow_checked() {
                        Ok(owner) => owner,
                        Err(Errno::EBUSY) => return Ok(Busy),
                        Err(error) => return Err(error),
                    };
                    if owner.filesystem.write_buffers.contains_key(&inode) {
                        return self.post_dirty_read(host, &owner, inode, binding, offset, len);
                    }
                    if owner.inode_has_pending_sync_work(inode) {
                        // A just-closed file has real immutable placements
                        // even before the next filesystem checkpoint. It
                        // is not a clean open view. Do not retain or fill it.
                        if owner.has_buffered_file_state(inode) || owner.has_read_only_projection(inode) {
                            return Ok(Unsupported);
                        }
                        owner.ensure_mounted_fence("read materialized file")
                            .map_err(|error| super::vfs_engine_impl::map_errno(&error))?;
                        let Some((file, source)) = Self::resident_file(&owner, inode)? else { return Ok(Unsupported); };
                        (None, self.fund_open_read(file, source, |n| Self::transient_read(n, host)).ok_or(Errno::EAGAIN)?)
                    } else {
                        let Some(view) = self.install_hosted_view(&owner, inode, Some(host))? else { return Ok(Unsupported); };
                        view
                    }
                }
            };
            view.hosted_recent.store(true, Ordering::Relaxed);
            let len = view.file.size.saturating_sub(offset).min(len as u64) as usize;
            let binding = ViewBinding { registry: Arc::clone(&self.open_file_reads),
                slot, dataset: self.dataset, binding, view };
            if !binding.current()? { return Ok(Busy); }
            if len == 0 {
                return Ok(Eof);
            }
            let size = binding.view.file.size;
            let read = ResolvingRead {
                phase: None, view: binding, host: host.clone(), stats: Arc::clone(&self.direct_manifest_stats),
                offset, len, next: 0, member_issued: false, manifest_stamp: None, rows: RangeRows::default(), output: None, composite: None, dirty_owner: slot.is_none().then(|| self.clone()),
                size, cancelled: false, deadline: Instant::now() + Duration::from_secs(30),
            };
            read.begin()
        })();
        match result { Err(Errno::EAGAIN) => Ok(Busy), other => other }
    }

    fn post_dirty_read(
        &self, host: &HostIo, owner: &PoolDatasetOwner, inode: InodeId,
        binding: (u64, u64), offset: u64, len: usize,
    ) -> Result<HostedReadPost, Errno> {
        use HostedReadPost::*;
        owner.ensure_mounted_fence("read dirty overlay").map_err(|e| super::vfs_engine_impl::map_errno(&e))?;
        if owner.has_read_only_projection(inode) { return Ok(Unsupported); }
        // Never call inode() here: a cache miss may synchronously read the
        // member. Dirty ingress installs this record in the resident tree.
        let Some(live) = owner.filesystem.state.inodes.get(&inode) else { return Ok(Unsupported); };
        if !Self::hosted_member_file(owner, live) { return Ok(Unsupported); }
        let size = owner.visible_size(inode, live.size);
        let len = size.saturating_sub(offset).min(len as u64) as usize;
        let buffer = &owner.filesystem.write_buffers[&inode];
        if len == 0 {
            return Ok(Eof);
        }
        if let Some((image, begin)) = buffer.shared_cover(offset, len) {
            if image.backing::<tidefs_local_object_store::host_io::RetainedInput>().is_some() {
                return HostedRead::snapshot(host, binding, size, Source::Dirty(image.clone(), begin..begin + len)).map(Pending);
            }
        }
        let base = owner.filesystem.buffered_write_base_records.get(&inode).map(FileContentIdentity::from);
        let base_len = base.map_or(len, |base| base.size.saturating_sub(offset).min(len as u64) as usize);
        // If every predecessor byte is covered, no member lookup or
        // private assembly is needed. A gap past the old EOF is a hole.
        if buffer.contains_range(offset, base_len as u64) {
            let pieces = buffer.intersections(offset, len).map(|(range, bytes)| (range.start, bytes));
            return match host.project_pieces(len, pieces).map_err(|_| Errno::EIO)? {
                Some(job) => Ok(Pending(HostedRead::captured(binding, size, Snapshot::Issued(job)))),
                None => Ok(Busy),
            };
        }
        let charge = |n: usize| host.reserve_read_scratch(n as u64).ok_or(Errno::EAGAIN);
        let credit = charge(len + std::mem::size_of::<HostedReadData>())?;
        let work = charge(buffer.overlay_plan_bytes(offset, len) + std::mem::size_of::<HostedRead>())?;
        let mut bytes = vec![0; len];
        let plan = buffer.capture_dirty(offset, &mut bytes);
        // A completely covered interval was captured above. Only a
        // genuinely missing range can start a member continuation.
        if !plan.needs_clean(0..base_len) { return Err(Errno::EIO); }
        let Some(file) = base else { return Ok(Unsupported); };
        let pool = owner.store.pool();
        let Some(source) = pool.hosted_member_source().map_err(store_errno)? else {
            return if pool.host_selector_busy() { Ok(Busy) } else { Ok(Unsupported) };
        };
        let view = self.fund_open_read(file, source, |n| Self::transient_read(n, host)).ok_or(Errno::EAGAIN)?;
        let view = ViewBinding { registry: Arc::clone(&self.open_file_reads), slot: None,
            dataset: self.dataset, binding, view };
        let composite = Composite { plan, base_len, bytes, charge: credit, _work_charge: work };
        let read = ResolvingRead {
            phase: None, view, host: host.clone(), stats: Arc::clone(&self.direct_manifest_stats),
            offset, len, next: 0, member_issued: false, manifest_stamp: None, rows: RangeRows::default(), output: None, composite: Some(composite),
            dirty_owner: Some(self.clone()), size, cancelled: false, deadline: Instant::now() + Duration::from_secs(30),
        };
        read.begin()
    }
}

enum Progress {
    Waiting,
    Record(Arc<VerifiedRecord>),
    Data(Data),
    Busy,
    Unsupported,
}

impl ResolvingRead {
    fn begin(mut self) -> Result<HostedReadPost, Errno> {
        use HostedReadPost::*;
        let first = self.start()?;
        match self.advance(first)? {
            Progress::Waiting => Ok(Pending(HostedRead(Request::View(self)))),
            // The first pass has no uncollected member result. A hit
            // must have entered Projection rather than answering locally.
            Progress::Data(_) => Err(Errno::EIO),
            Progress::Busy => Ok(Busy),
            Progress::Unsupported => Ok(Unsupported),
            Progress::Record(_) => unreachable!("advance consumes records"),
        }
    }

    /// `None` while pending means retry admission, not provider readiness.
    pub fn readiness(&self) -> Option<BorrowedFd<'_>> {
        match self.phase.as_ref()? {
            Phase::Drive(driver) => match &driver.decoding {
                Some(task) => Some(task.readiness()),
                None => driver.member.readiness(),
            },
            Phase::Projection(job) => Some(job.readiness()),
            Phase::Join { wake, .. } => Some(wake.as_ref().as_fd()),
            Phase::RetryRecord(_) | Phase::RetryAccept(_) | Phase::Deliver(_) | Phase::Rejoin(..) => None,
        }
    }

    /// Bind admission and every later join to the carrier's original cut.
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = deadline;
        if let Some(Phase::Join { subscriber, .. }) = &self.phase {
            *subscriber.lock().unwrap() = deadline;
        }
    }

    /// The original carrier may still drive a flight after its own reply
    /// expires, but never past every live subscriber's original deadline.
    pub fn shared_deadline(&self, now: Instant) -> Option<Instant> {
        match &self.phase {
            Some(Phase::Drive(driver) | Phase::Rejoin(driver, _)) => driver.flight.subscriber_deadline(now),
            _ => None,
        }
    }

    /// Detach a join subscription immediately; never wait for the shared
    /// eventfd to become readable to withdraw this reply's interest.
    pub fn cancel(&mut self) {
        self.cancelled = true;
        if matches!(&self.phase, Some(Phase::Join { .. })) { self.phase = None; }
    }

    /// Expiry is custody-only: consume one already-returned terminal,
    /// never advance the plan, accept bytes, or take an owner turn.
    pub fn expire(mut self) {
        let Some(phase) = self.phase.take() else { return; };
        match phase {
            Phase::Rejoin(driver, _) => driver.flight.finish(Err(Errno::EAGAIN)),
            Phase::Drive(driver) if driver.decoding.is_some() => {
                // The input has returned. Dropping this receiver cannot
                // release the worker's input or output before it finishes.
                driver.flight.finish(Err(Errno::EAGAIN));
            }
            Phase::Drive(mut driver) => {
                let error = match driver.member.drain_returned() {
                    // This flight has no verified result. An unexpired
                    // joiner may replan under its own original deadline.
                    Ok(true) => Errno::EAGAIN,
                    Ok(false) => {
                        // Fence before waking joiners; Drop leaves the
                        // actually lent member's raw reuse pin in place.
                        self.host.disconnect();
                        Errno::EIO
                    }
                    // A terminal syscall error is not an admission retry.
                    // Pending already revokes a malformed or lost status.
                    Err(_) => Errno::EIO,
                };
                driver.flight.finish(Err(error));
            }
            Phase::Projection(job) => job.expire(),
            Phase::Join { .. } | Phase::RetryRecord(_) | Phase::RetryAccept(_) | Phase::Deliver(_) => {}
        }
    }

    pub fn collect(&mut self, current_binding: Option<(u64, u64)>) -> Result<HostedReadPoll, Errno> {
        match self.collect_inner(current_binding) {
            Err(Errno::ESTALE) => Ok(HostedReadPoll::Stale),
            other => other,
        }
    }

    fn collect_inner(&mut self, current_binding: Option<(u64, u64)>) -> Result<HostedReadPoll, Errno> {
        if current_binding != Some(self.view.binding) || Instant::now() >= self.deadline {
            self.cancel();
        }
        if self.cancelled && self.phase.is_none() { return Ok(HostedReadPoll::Cancelled); }
        let phase = self.phase.take().ok_or(Errno::EIO)?;
        let record = match phase {
            Phase::RetryRecord(key) => {
                if self.cancelled { return Ok(HostedReadPoll::Cancelled); }
                let result = self.post_record(key)?;
                return self.finish_progress(result);
            }
            Phase::RetryAccept(record) => record,
            Phase::Deliver(data) => return self.deliver(data),
            Phase::Projection(mut job) => {
                let Some(image) = job.poll().map_err(|_| Errno::EIO)? else {
                    self.phase = Some(Phase::Projection(job));
                    return Ok(HostedReadPoll::Pending);
                };
                return self.deliver(Data::Window(image));
            }
            Phase::Rejoin(driver, record) => return self.finish_flight(driver, record),
            Phase::Drive(mut driver) if self.cancelled && driver.flight.cancel_if_alone() => {
                if driver.decoding.is_none() && !driver.member.drain_returned().map_err(store_errno)? {
                    self.phase = Some(Phase::Drive(driver));
                    return Ok(HostedReadPoll::Pending);
                }
                driver.flight.finish(Err(Errno::EAGAIN));
                return Ok(HostedReadPoll::Cancelled);
            }
            Phase::Drive(mut driver) => {
                let result = if let Some(task) = &mut driver.decoding {
                    match task.poll() {
                        Ok(None) => { self.phase = Some(Phase::Drive(driver)); return Ok(HostedReadPoll::Pending); }
                        Ok(Some(decoded)) => decoded,
                        Err(_) => Err(Errno::EIO),
                    }
                } else {
                    match driver.member.collect_paid(&mut driver.space).map_err(store_errno) {
                        Ok(None) => { self.phase = Some(Phase::Drive(driver)); return Ok(HostedReadPoll::Pending); }
                        Ok(Some(record)) => {
                            self.cancelled |= Instant::now() >= self.deadline;
                            if self.cancelled && driver.flight.cancel_if_alone() {
                                driver.flight.finish(Err(Errno::EAGAIN));
                                return Ok(HostedReadPoll::Cancelled);
                            }
                            let space = driver.space.take().expect("funded frame result");
                            match self.share(&driver.member, driver.flight.key, record, space,
                                driver.codec.take(), &mut driver.decoding) {
                                Ok(Some(record)) => Ok(record),
                                Ok(None) => { self.phase = Some(Phase::Drive(driver)); return Ok(HostedReadPoll::Pending); }
                                Err(error) => Err(error),
                            }
                        }
                        Err(error) => Err(error),
                    }
                };
                match result {
                    Ok(record) => return self.finish_flight(driver, record),
                    Err(error) => { driver.flight.finish(Err(error)); return Err(error); }
                }
            }
            Phase::Join { flight, wake, subscriber } => {
                if self.cancelled { return Ok(HostedReadPoll::Cancelled); }
                let result = flight.state.lock().unwrap().result.clone();
                let Some(result) = result else {
                    self.phase = Some(Phase::Join { flight, wake, subscriber });
                    return Ok(HostedReadPoll::Pending);
                };
                result?
            }
        };
        if self.cancelled { return Ok(HostedReadPoll::Cancelled); }
        self.finish_progress(Progress::Record(record))
    }

    fn finish_progress(&mut self, progress: Progress) -> Result<HostedReadPoll, Errno> {
        match self.advance(progress)? {
            Progress::Waiting => Ok(HostedReadPoll::Pending),
            Progress::Data(data) => self.deliver(data),
            Progress::Busy => Err(Errno::EAGAIN),
            Progress::Unsupported => Ok(HostedReadPoll::Replan),
            Progress::Record(_) => unreachable!("advance consumes records"),
        }
    }

    fn deliver(&mut self, data: Data) -> Result<HostedReadPoll, Errno> {
        if self.cancelled || Instant::now() >= self.deadline { return Ok(HostedReadPoll::Cancelled); }
        match self.validate_reply(&data) {
            Ok(()) if Instant::now() >= self.deadline => Ok(HostedReadPoll::Cancelled),
            Ok(()) => Ok(HostedReadPoll::Ready(self.make_reply(data))),
            Err(Errno::EAGAIN) => {
                self.phase = Some(Phase::Deliver(data));
                Ok(HostedReadPoll::Pending)
            }
            Err(error) => Err(error),
        }
    }

    fn keyspace(&self) -> FilesystemObjectKeyspace {
        FilesystemObjectKeyspace::new(DatasetId::from_bytes(self.view.dataset))
    }

    fn start(&mut self) -> Result<Progress, Errno> {
        let file = self.view.view.file;
        let plan = {
            let cache = self.view.view.hosted_cache.try_lock().map_err(lock_errno)?;
            match cache.manifest.as_ref() {
                Some(entry) if self.view.matches(&entry.stamp)? => {
                    Some((entry.stamp.clone(), self.plan_chunks(&entry.manifest)?))
                }
                _ => None,
            }
        };
        if self.view.slot.is_some() {
            if let Ok(mut stats) = self.stats.try_lock() {
                stats.record(&self.view.dataset, |stats| {
                    if plan.is_some() { stats.hits = stats.hits.saturating_add(1); }
                    else { stats.misses = stats.misses.saturating_add(1); }
                });
            }
        }
        if let Some((stamp, chunks)) = plan {
            self.manifest_stamp = Some(stamp);
            return self.start_chunks(chunks);
        }
        self.post_record(ReadKey { key: hosted_read::content_key(self.keyspace(), file), expected: None, checksum: None })
    }

    fn project_resident(&mut self, rows: &mut RangeRows) -> Result<Option<Progress>, Errno> {
        if !rows.rest.is_empty() || self.composite.is_some()
            || rows.head[0].as_ref().is_some_and(|row| row.chunk.output == (0..self.len))
        { return Ok(None); }
        // At most the two resident frames. Check every stamp again at
        // delivery. Never hold the cache index across the copy or post.
        let mut captured = [None, None];
        let cache = self.view.view.hosted_cache.try_lock().map_err(lock_errno)?;
        for (slot, row) in captured.iter_mut().zip(rows.head.iter_mut().flatten()) {
            let key = ReadKey::chunk(&row.chunk);
            let Some(record) = cache.frames.iter().flatten().find(|frame| frame.key == key) else { return Ok(None); };
            if !self.view.matches(record.stamp())? { return Ok(None); }
            let slice = record.slice(self.view.view.file.inode, &row.chunk)?;
            if slice.len() != row.chunk.output.len() || row.chunk.output.end > self.len
                || record.bytes().get(slice.clone()).is_none()
            { return Err(Errno::EIO); }
            *slot = Some((Arc::clone(record), slice, row.chunk.output.start));
            row.stamp = Some(record.stamp().clone());
        }
        drop(cache);
        if !self.view.current()? { return Ok(Some(Progress::Busy)); }
        let pieces = captured.iter().flatten().map(|(frame, slice, start)| (*start, &frame.bytes()[slice.clone()]));
        let job = self.host.project_pieces(self.len, pieces).map_err(|_| Errno::EIO)?;
        Ok(Some(self.project(job)))
    }

    fn project(&mut self, job: Option<ReadProjection<Source>>) -> Progress {
        let Some(job) = job else { return Progress::Busy; };
        self.phase = Some(Phase::Projection(job));
        Progress::Waiting
    }

    fn post_record(&mut self, key: ReadKey) -> Result<Progress, Errno> {
        match self.try_post_record(key) {
            Ok(Progress::Busy) | Err(Errno::EAGAIN) => {
                self.phase = Some(Phase::RetryRecord(key));
                Ok(Progress::Waiting)
            }
            result => result,
        }
    }

    fn try_post_record(&mut self, key: ReadKey) -> Result<Progress, Errno> {
        if self.host.lost() { return Err(Errno::EIO); }
        if !self.view.current()? { return Err(Errno::ESTALE); }
        let mut cache = self.view.view.hosted_cache.try_lock().map_err(lock_errno)?;
        for index in 0..cache.frames.len() {
            let Some(record) = cache.frames[index].as_ref().filter(|record| record.key == key) else { continue; };
            if self.view.matches(record.stamp())? {
                let record = Arc::clone(record);
                cache.frames.swap(0, index);
                return Ok(Progress::Record(record));
            }
            cache.frames[index] = None;
        }
        if let Some(flight) = cache.flights.iter().filter_map(Weak::upgrade)
            .find(|flight| flight.key == key && !flight.finished())
        {
            self.phase = Some(flight.join(self.deadline)?);
            self.member_issued = true;
            return Ok(Progress::Waiting);
        }
        let Some(slot) = cache.flights.iter_mut().find(|slot| slot.upgrade().is_none_or(|flight| flight.finished())) else {
            return Ok(Progress::Busy);
        };
        let Some(space) = self.host.reserve_read_result() else { return Ok(Progress::Busy); };
        // The authenticated row fixes the decoded size, but does not
        // distinguish plain from LZ4. Reserve the possible decode before
        // sending either leg. A plain terminal simply returns this credit.
        let chunk = key.expected.is_some() && cfg!(feature = "data-policy");
        let codec = if chunk {
            let len = self.current_chunk(key)?.len();
            let bytes = len + std::mem::size_of::<VerifiedRecord>();
            let Some(output) = self.host.reserve_read_scratch(bytes as u64) else { return Ok(Progress::Busy); };
            let completion = match self.view.view.source.hosted_worker_budget().prepare_decode_return(len) {
                Ok(completion) => completion,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Progress::Busy),
                Err(_) => return Err(Errno::EIO),
            };
            Some(CodecCredit { output, completion })
        } else { None };
        let Some(mut member) = self.view.view.source.pin_hosted() else { return Ok(Progress::Busy); };
        let leaf = if key.expected.is_none() && self.composite.is_none() && self.view.slot.is_some() {
            hosted_read::leaf_hint(self.keyspace(), self.view.view.file)
        } else { None };
        let posted = if let Some((parent_len, leaf, len)) = leaf {
            member.post_parent(&self.host, key.key, parent_len, leaf, len, &space)
        } else {
            member.post_read_result(&self.host, key.key, key.expected, chunk, &space)
        };
        match posted.map_err(store_errno)? {
            HostedMemberPost::Posted => {
                self.member_issued = true;
                let flight = Arc::new(Flight { key, state: Mutex::default() });
                *slot = Arc::downgrade(&flight);
                self.phase = Some(Phase::Drive(Driver { flight, member, space: Some(space), codec, decoding: None }));
                Ok(Progress::Waiting)
            }
            HostedMemberPost::Busy => Ok(Progress::Busy),
            HostedMemberPost::Unsupported => Ok(Progress::Unsupported),
        }
    }

    fn current_chunk(&self, key: ReadKey) -> Result<&Chunk, Errno> {
        let row = if self.next < self.rows.head.len() {
            self.rows.head[self.next].as_ref()
        } else {
            self.rows.rest.get(self.next - self.rows.head.len())
        }.ok_or(Errno::EIO)?;
        let chunk = &row.chunk;
        if key != ReadKey::chunk(chunk) { return Err(Errno::EIO); }
        Ok(chunk)
    }

    fn share(&self, member: &HostedMemberRead, key: ReadKey, mut record: HostedMemberRecord, space: ReadResultSpace,
        codec: Option<CodecCredit>, decoding: &mut Option<Computation<Decoded>>) -> Result<Option<Arc<VerifiedRecord>>, Errno>
    {
        let returning = |record, space, whole_file| Arc::new(VerifiedRecord {
            key, body: RecordBody::Raw(record), whole_file,
            _charge: RecordSpace::Returning { _space: space, _decoded: None },
        });
        if key.expected.is_none() {
            let file = self.view.view.file;
            let whole_file = if hosted_read::is_manifest(record.bytes()) {
                // An ordinary manifest keeps its own cache and range plan.
                // For the single contiguous leaf, all joiners instead get
                // one checked image. Each projects its own requested range.
                let Some(leaf) = record.leaf_hint() else { return Ok(Some(returning(record, space, None))); };
                let errno = |error| super::vfs_engine_impl::map_errno(&error);
                let Some(chunk) = hosted_read::whole_leaf(file, self.keyspace(), leaf, record.bytes()).map_err(errno)?
                else { return Ok(Some(returning(record, space, None))); };
                member.select_returned_leaf(&mut record, leaf, chunk.expected).map_err(store_errno)?;
                match chunk.inspect(file.inode, &record).map_err(errno)? {
                    hosted_read::InspectedChunk::Plain(payload) if payload.len() as u64 == file.size => Some(payload),
                    _ => return Err(Errno::EIO),
                }
            } else {
                Some(hosted_read::inline_payload(file, record.bytes())
                    .map_err(|error| super::vfs_engine_impl::map_errno(&error))?)
            };
            if self.view.slot.is_none() { return Ok(Some(returning(record, space, whole_file))); }
            let bytes = (record.image_len() + std::mem::size_of::<VerifiedRecord>()) as u64;
            let Some(charge) = self.resident_frame_space(bytes) else {
                return Ok(Some(returning(record, space, whole_file)));
            };
            record.release_wide_for_resident();
            let record = Arc::new(VerifiedRecord { key, body: RecordBody::Raw(record), whole_file, _charge: charge });
            drop(space);
            return Ok(Some(record));
        }
        let chunk = self.current_chunk(key)?;
        let inspected = chunk.inspect(self.view.view.file.inode, &record)
            .map_err(|error| super::vfs_engine_impl::map_errno(&error))?;

        // Unlink the older resident before buying another descriptor. An
        // outstanding reply still owns the old bytes and descriptor credit.
        if self.view.slot.is_some() {
            if let Ok(mut cache) = self.view.view.hosted_cache.try_lock() {
                cache.frames[1] = None;
            }
        }

        let record = match inspected {
            hosted_read::InspectedChunk::Plain(_) => {
                let bytes = (record.image_len() + std::mem::size_of::<VerifiedRecord>()) as u64;
                let Some(charge) = self.resident_frame_space(bytes) else {
                    return Ok(Some(returning(record, space, None)));
                };
                record.release_wide_for_resident();
                drop(space);
                Arc::new(VerifiedRecord { key, body: RecordBody::Raw(record), whole_file: None, _charge: charge })
            }
            hosted_read::InspectedChunk::Lz4(payload) => {
                let len = chunk.len();
                let bytes = (len + std::mem::size_of::<VerifiedRecord>()) as u64;
                let CodecCredit { output, completion } = codec.ok_or(Errno::EIO)?;
                let (charge, input) = if let Some(resident) = self.resident_frame_space(bytes) {
                    // Move the unallocated output to resident credit. The
                    // compressed source keeps its separate debit until use.
                    drop(output);
                    (resident, Some(space))
                } else {
                    (RecordSpace::Returning { _space: space, _decoded: Some(output) }, None)
                };
                let job = move || {
                    let _input = input;
                    let image = Chunk::decode(len, &record.bytes()[payload]).map_err(|_| Errno::EIO)?;
                    if image.len() != len { return Err(Errno::EIO); }
                    let stamp = record.stamp().clone();
                    Ok(Arc::new(VerifiedRecord { key, body: RecordBody::Decoded { stamp, image },
                        whole_file: None, _charge: charge }))
                };
                return match self.view.view.source.hosted_worker_budget()
                    .decode_return(completion, job).map_err(|_| Errno::EIO)? {
                    ComputeOutcome::Pending(task) => { *decoding = Some(task); Ok(None) }
                    ComputeOutcome::Inline(result) => result.map(Some),
                };
            }
        };
        Ok(Some(record))
    }

    /// One validation and retention decision for inline bytes, leaf
    /// projections and both synchronous and deferred codec returns.
    fn finish_flight(&mut self, driver: Driver, record: Arc<VerifiedRecord>) -> Result<HostedReadPoll, Errno> {
        self.cancelled |= Instant::now() >= self.deadline;
        if self.cancelled && driver.flight.cancel_if_alone() {
            driver.flight.finish(Err(Errno::EAGAIN));
            return Ok(HostedReadPoll::Cancelled);
        }
        let current = self.view.selected().and_then(|current| {
            if current { self.view.matches(record.stamp()) } else { Ok(false) }
        });
        match current {
            Err(Errno::EAGAIN) => {
                self.phase = Some(Phase::Rejoin(driver, record));
                return Ok(HostedReadPoll::Pending);
            }
            Err(error) => { driver.flight.finish(Err(error)); return Err(error); }
            Ok(false) => {
                driver.flight.finish(Err(Errno::ESTALE));
                return Ok(HostedReadPoll::Stale);
            }
            Ok(true) => {}
        }
        self.remember_record(&record);
        driver.flight.finish(Ok(Arc::clone(&record)));
        if self.cancelled || Instant::now() >= self.deadline { return Ok(HostedReadPoll::Cancelled); }
        self.finish_progress(Progress::Record(record))
    }

    fn resident_frame_space(&self, bytes: u64) -> Option<RecordSpace> {
        self.view.slot?;
        let fd = ResidentFrameFd::acquire()?;
        let cache = self.view.charge(BudgetCategory::DataCache, bytes)?;
        Some(RecordSpace::Resident { _cache: cache, _fd: fd })
    }

    fn remember_record(&self, record: &Arc<VerifiedRecord>) {
        if matches!(&record._charge, RecordSpace::Resident { .. }) && self.view.view.source.hosted_generation_current() {
            if let Ok(mut cache) = self.view.view.hosted_cache.try_lock() {
                cache.frames.swap(0, 1);
                cache.frames[0] = Some(Arc::clone(record));
            }
        }
    }

    fn plan_chunks(&self, manifest: &ContentManifestObject) -> Result<Option<RangeRows>, Errno> {
        let mut rows = RangeRows::default();
        let len = self.composite.as_ref().map_or(self.len, |composite| composite.base_len);
        let supported = hosted_read::chunks(manifest, self.keyspace(), self.offset, len, |chunk, limit| {
            self.composite.as_ref().is_some_and(|c| !c.plan.needs_clean(chunk.output.clone()))
                || rows.add(&self.host, chunk, limit)
        });
        rows.finish(supported)
    }

    fn assembly(&self) -> Result<Assembly, Errno> {
        let credit = self.host.reserve_read_scratch(self.len as u64).ok_or(Errno::EAGAIN)?;
        Ok(Assembly { bytes: vec![0; self.len], _charge: credit })
    }

    fn start_chunks(&mut self, rows: Option<RangeRows>) -> Result<Progress, Errno> {
        let Some(mut rows) = rows else { return Ok(Progress::Unsupported); };
        // A member (including an accepted shared flight) already performed
        // this request's READ. Otherwise project all resident pieces once.
        if !self.member_issued {
            if let Some(progress) = self.project_resident(&mut rows)? {
                self.rows = rows;
                return Ok(progress);
            }
        }
        let Some(first) = rows.head[0].as_ref() else {
            let data = match self.composite.take() {
                Some(composite) => composite.finish(),
                None => Data::Owned(self.assembly()?),
            };
            return Ok(Progress::Data(data));
        };
        if self.composite.is_none() && (rows.head[1].is_some() || first.chunk.output != (0..self.len)) {
            // Charge and allocate before posting, never abandon a provider
            // operation on a later assembly refusal.
            self.output = Some(self.assembly()?);
        }
        self.rows = rows;
        self.post_next()
    }

    fn post_next(&mut self) -> Result<Progress, Errno> {
        let row = &self.rows.get_mut(self.next).expect("next hosted read chunk").chunk;
        let key = ReadKey::chunk(row);
        self.post_record(key)
    }

    fn advance(&mut self, mut result: Progress) -> Result<Progress, Errno> {
        while let Progress::Record(record) = result {
            result = self.accept(record)?;
        }
        // RetryRecord and RetryAccept can themselves find a resident. Only
        // an issued or joined member read already paid for this request.
        if !self.member_issued {
            match result {
                Progress::Data(Data::Image(record, range)) => {
                    if !self.view.current()? { return Ok(Progress::Busy); }
                    let job = self.host.project(Source::Record(record, range)).map_err(|_| Errno::EIO)?;
                    return Ok(self.project(job));
                }
                // The resident set changed between planning and a retry:
                // no transfer started, so recapture the complete view rather
                // than return an unserved local assembly or copy it again.
                Progress::Data(_) => return Ok(Progress::Busy),
                _ => (),
            }
        }
        Ok(result)
    }

    fn accept(&mut self, record: Arc<VerifiedRecord>) -> Result<Progress, Errno> {
        if self.host.lost() { return Err(Errno::EIO); }
        match self.view.selected() {
            Ok(true) => (),
            Ok(false) => return Err(Errno::ESTALE),
            Err(Errno::EAGAIN) => {
                self.phase = Some(Phase::RetryAccept(record));
                return Ok(Progress::Waiting);
            }
            Err(error) => return Err(error),
        }
        let file = self.view.view.file;
        if let Some(row) = self.rows.get_mut(self.next) {
            let chunk = &row.chunk;
            let range = record.slice(file.inode, chunk)?;
            row.stamp = Some(record.stamp().clone());
            if let Some(composite) = self.composite.as_mut() {
                composite.clean(chunk.output.clone(), &record.bytes()[range]);
            } else if let Some(output) = self.output.as_mut() {
                output.bytes[chunk.output.clone()].copy_from_slice(&record.bytes()[range]);
            } else {
                return Ok(Progress::Data(Data::Image(record, range)));
            }
            drop(record);
            self.next += 1;
            if self.rows.get_mut(self.next).is_some() { return self.post_next(); }
            if let Some(composite) = self.composite.take() {
                return Ok(Progress::Data(composite.finish()));
            }
            return Ok(Progress::Data(Data::Owned(self.output.take().expect("assembled hosted reply"))));
        }
        let stamp = record.stamp().clone();
        self.manifest_stamp = Some(stamp.clone());
        let raw = record.bytes();
        let errno = |e| super::vfs_engine_impl::map_errno(&e);
        if let Some(payload) = &record.whole_file {
            let len = self.composite.as_ref().map_or(self.len, |composite| composite.base_len);
            let range = hosted_read::inline_projection(payload, self.offset, len).ok_or(Errno::EIO)?;
            if let Some(mut composite) = self.composite.take() {
                composite.clean(0..len, &raw[range]);
                drop(record);
                return Ok(Progress::Data(composite.finish()));
            }
            return Ok(Progress::Data(Data::Image(record, range)));
        }
        if !hosted_read::is_manifest(raw) { return Err(Errno::EIO); }
        let wide = matches!(&record.body, RecordBody::Raw(body) if body.is_wide_return());
        if wide || self.composite.is_some() {
            // A wide layout is too large for the small decoded-layout
            // cache. Validate every row in the verified image, retaining
            // only request rows; joiners need no full decoded copy.
            let mut rows = RangeRows::default();
            let len = self.composite.as_ref().map_or(self.len, |composite| composite.base_len);
            let supported = hosted_read::composite_chunks(file, raw, self.keyspace(), self.offset,
                len, |chunk, limit| self.composite.as_ref().is_some_and(|composite|
                    !composite.plan.needs_clean(chunk.output.clone())) || rows.add(&self.host, chunk, limit))
                .map_err(errno)?;
            drop(record);
            return self.start_chunks(rows.finish(supported)?);
        }
        match hosted_read::decode(file, raw).map_err(errno)? {
            ContentLayout::Inline(_) => unreachable!("checked hosted manifest tag"),
            ContentLayout::Chunked(manifest) => {
                let chunks = self.plan_chunks(&manifest)?;
                if self.view.slot.is_some() && self.view.view.source.hosted_generation_current() {
                    self.retain(manifest, stamp);
                }
                self.start_chunks(chunks)
            }
        }
    }

    fn make_reply(&mut self, backing: Data) -> HostedReadData {
        let cache = self.view.slot.is_some().then(|| CacheWitness {
            view: self.view.clone(),
            manifest: self.manifest_stamp.take(),
            rows: std::mem::take(&mut self.rows),
        });
        HostedReadData { backing, size: self.size, cache }
    }

    fn validate_reply(&self, backing: &Data) -> Result<(), Errno> {
        if let Some(owner) = &self.dirty_owner {
            let guard = owner.try_borrow_checked().map_err(|error| if error == Errno::EBUSY { Errno::EAGAIN } else { error })?;
            guard.ensure_mounted_fence("deliver transient read")
                .map_err(|error| super::vfs_engine_impl::map_errno(&error))?;
            if guard.filesystem.state.corrupted_inodes.contains(&self.view.view.file.inode) {
                return Err(Errno::EIO);
            }
            if !matches!(backing, Data::Composite { .. }) {
                let file = self.view.view.file;
                if guard.has_buffered_file_state(file.inode) || guard.has_read_only_projection(file.inode)
                    || SharedPoolDatasetOwner::resident_identity(&guard, file.inode) != Some(file)
                { return Err(Errno::ESTALE); }
            }
        }
        if let Some(stamp) = &self.manifest_stamp {
            if !self.view.matches(stamp)? { return Err(Errno::ESTALE); }
        }
        for row in self.rows.iter() {
            let stamp = row.stamp.as_ref().ok_or(Errno::EIO)?;
            if !self.view.matches(stamp)? { return Err(Errno::ESTALE); }
        }
        // Direct projections without a manifest or leaf stamp cannot
        // borrow the exception for a checked, still-selected record.
        let selected = if self.manifest_stamp.is_some() || self.rows.iter().next().is_some() {
            self.view.selected()?
        } else { self.view.current()? };
        if !selected { return Err(Errno::ESTALE); }
        if self.host.lost() { return Err(Errno::EIO); }
        Ok(())
    }

    fn retain(&self, manifest: ContentManifestObject, stamp: HostedReadStamp) {
        let bytes = (manifest.chunks.capacity() * std::mem::size_of::<crate::ContentChunkRef>()) as u64;
        if bytes > OpenFileRead::MAX_CACHED_MANIFEST_BYTES as u64 { return; }
        let Ok(mut cache) = self.view.view.hosted_cache.try_lock() else { return; };
        if cache.manifest.as_ref().is_some_and(|entry| self.view.matches(&entry.stamp).unwrap_or(true)) { return; }
        let Some(charge) = self.view.charge(BudgetCategory::InodeState, bytes) else { return; };
        let mut stats = self.stats.lock().unwrap();
        stats.record(&self.view.dataset, |stats| {
            stats.fills = stats.fills.saturating_add(1);
            stats.retained_entries += 1;
            stats.retained_bytes += charge.credit.size;
        });
        drop(stats);
        cache.manifest = Some(HostedManifest { stamp, manifest, charge, stats: Arc::clone(&self.stats) });
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::vfs_engine_impl::VfsLocalFileSystem;
    use crate::RootAuthenticationKey;
    use tidefs_local_object_store::StoreOptions;
    use tidefs_types_vfs_core::RequestCtx;
    use tidefs_vfs_engine::VfsEngine;

    #[test]
    fn flight_interest_is_independent_of_the_shared_wake() {
        let flight = Arc::new(Flight {
            key: ReadKey { key: ObjectKey::from_bytes([7; 32]), expected: None, checksum: None },
            state: Mutex::default(),
        });
        let now = Instant::now();
        let origin_cut = now + Duration::from_secs(10);
        let survivor_cut = origin_cut + Duration::from_secs(10);
        let Phase::Join { subscriber: early, .. } = flight.join(origin_cut).ok().unwrap() else { panic!("expected a subscription"); };
        let Phase::Join { subscriber: survivor, wake, .. } = flight.join(survivor_cut).ok().unwrap() else { panic!("expected a sibling"); };
        assert_eq!(flight.subscriber_deadline(origin_cut), Some(survivor_cut));
        assert!(!flight.cancel_if_alone());
        drop((early, survivor));
        assert!(Arc::strong_count(&wake) > 1, "the shared fd still has an observer");
        assert!(flight.cancel_if_alone(), "fd ownership is not reply interest");
        assert!(matches!(flight.join(survivor_cut), Err(Errno::EAGAIN)));
    }

    #[test]
    fn guarded_mask_reads_only_the_uncovered_chunk() {
        let root = tempfile::tempdir().unwrap();
        let mut fs = PoolDatasetOwner::open_with_block_devices(
            root.path(), &{
                let file = root.path().join("member.img");
                std::fs::File::create(&file).unwrap().set_len(64 << 20).unwrap();
                [file]
            }, StoreOptions::default(), RootAuthenticationKey::demo_key(),
        ).unwrap();
        fs.stop_background_scheduler();
        let inode = fs.create_file("/file", 0o644).unwrap().inode_id;
        let grain = super::super::content_chunk_size() as usize;
        let mut original = vec![0x31; grain * 2];
        original[grain..].fill(0x32);
        fs.write_file_by_inode(inode, 0, &original).unwrap();
        fs.flush_write_buffer(inode).unwrap();
        let record = fs.committed_record_for_buffered_read(inode, &fs.inode(inode).unwrap());
        let super::super::ContentLayout::Chunked(manifest) = fs.read_committed_content_layout(inode, &record).unwrap()
            else { panic!("expected a two-chunk predecessor"); };
        let row = &manifest.chunks[0];
        let key = fs.object_keyspace().content_chunk(inode, row.data_version, row.chunk_index);
        fs.store.pool_mut().delete(super::super::DeviceIoClass::Data, key).unwrap();
        let mut edits = super::super::WriteBuffer::new(Default::default());
        edits.ingest(&vec![0x55; grain], 0);
        let mut output = vec![0; original.len()];
        fs.read_masked_predecessor(inode, &record, 0, &mut output, &edits).unwrap();
        edits.overlay_range(0, &mut output);
        assert_eq!(&output[..grain], &vec![0x55; grain]);
        assert_eq!(&output[grain..], &original[grain..]);
        let no_edits = super::super::WriteBuffer::new(Default::default());
        assert!(fs.read_masked_predecessor(inode, &record, 0, &mut output, &no_edits).is_err());
    }

    #[cfg(feature = "data-policy")]
    #[test]
    #[ignore = "requires isolated Linux root and a running production tidefs-io provider"]
    fn posted_compressed_file_read_keeps_its_output_when_scratch_fills() {
        use rustix::fs::{flock, FlockOperation};
        let root = tempfile::tempdir().unwrap();
        let members = [root.path().join("member.img")];
        std::fs::File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
        let mut fs = PoolDatasetOwner::open_with_block_devices(
            root.path(), &members, StoreOptions::default(), RootAuthenticationKey::demo_key(),
        ).unwrap();
        fs.stop_background_scheduler();
        fs.filesystem.content_compression_policy = crate::ContentCompressionPolicy::lz4_default();
        let inode = fs.create_file("/file", 0o644).unwrap().inode_id;
        let grain = crate::content_chunk_size() as usize;
        let contents = vec![0x6a; grain];
        fs.write_file_by_inode(inode, 0, &contents).unwrap();
        fs.sync_all().unwrap();
        let committed = fs.committed_record_for_buffered_read(inode, &fs.inode(inode).unwrap());
        let crate::ContentLayout::Chunked(manifest) = fs.read_committed_content_layout(inode, &committed).unwrap()
            else { panic!("expected a cold manifest-backed read"); };
        let row = &manifest.chunks[0];
        let key = fs.object_keyspace().content_chunk(inode, row.data_version, row.chunk_index);
        let wire = fs.store.pool().get(crate::DeviceIoClass::Data, key).unwrap().unwrap();
        assert!(wire.len() < grain, "fixture must store a compressed frame");

        let claim = std::fs::File::create(root.path().join("provider-claim")).unwrap();
        flock(&claim, FlockOperation::LockShared).unwrap();
        fs.store.pool().admit_fixture_host(claim).unwrap();
        let shared = SharedPoolDatasetOwner::new(fs);
        shared.join_host_io(Some(1), true).unwrap();
        let host = shared.host_io().unwrap();
        let engine = VfsLocalFileSystem::from_shared_filesystem(shared.clone());
        let ctx = RequestCtx { uid: 0, gid: 0, pid: 1, umask: 0o022, groups: vec![0] };
        let handle = engine.open(inode, 0, &ctx).unwrap();
        let binding = (handle.fh_id.0, engine.handle_incarnation(&handle).unwrap());
        let baseline = host.read_terminals().0;
        let HostedReadPost::Pending(mut read) = shared.post_hosted_read(host, inode, binding, 0, grain).unwrap()
            else { panic!("fixture must enter the carrier's actual hosted reader"); };
        let until = Instant::now() + Duration::from_secs(5);
        read.set_deadline(until);
        while !matches!(&read.0, Request::View(ResolvingRead { phase: Some(Phase::Drive(driver)), .. }) if driver.flight.key.expected.is_some()) {
            assert!(matches!(read.collect(Some(binding)).unwrap(), HostedReadPoll::Pending));
            assert!(Instant::now() < until, "compressed frame was not posted");
            std::thread::sleep(Duration::from_millis(1));
        }

        // The FUSE file can no longer become resident either. Saturate all
        // remaining import scratch after the checked row has posted.
        let Request::View(view) = &mut read.0 else { unreachable!() };
        view.view.slot = None;
        let mut held = Vec::new();
        let mut step = 1 << 20;
        while step > 0 {
            while let Some(debit) = host.reserve_read_scratch(step) { held.push(debit); }
            step /= 2;
        }
        assert!(host.reserve_read_scratch(1).is_none());
        loop {
            match read.collect(Some(binding)).unwrap() {
                HostedReadPoll::Pending => (),
                HostedReadPoll::Ready(data) => {
                    assert_eq!(data.bytes(), contents.as_slice());
                    break;
                }
                _ => panic!("decode pressure must not cause another plan"),
            }
            assert!(Instant::now() < until, "paid decode did not return");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(host.read_terminals().0 - baseline, 2, "exactly the manifest and one compressed frame");
        drop((held, read));
        engine.release(&handle).unwrap();
        shared.close_joined_pool(Duration::from_secs(1), false).unwrap();
        shared.retire_host_io().unwrap();
    }

    #[test]
    fn open_read_recaptures_selected_identity_after_arc_eviction() {
        let root = tempfile::tempdir().unwrap();
        let members = [root.path().join("member.img")];
        std::fs::File::create(&members[0]).unwrap().set_len(64 << 20).unwrap();
        let open = || {
            let mut fs = PoolDatasetOwner::open_with_block_devices(
                root.path(), &members, StoreOptions::default(), RootAuthenticationKey::demo_key(),
            ).unwrap();
            fs.stop_background_scheduler();
            fs
        };
        let mut fs = open();
        let inode = fs.create_file("/file", 0o644).unwrap().inode_id;
        fs.write_file_by_inode(inode, 0, &[0x35; 4096]).unwrap();
        fs.close_mounted().unwrap();
        drop(fs);

        let shared = SharedPoolDatasetOwner::new(open());
        let engine = VfsLocalFileSystem::from_shared_filesystem(shared.clone());
        let ctx = RequestCtx { uid: 0, gid: 0, pid: 1, umask: 0o022, groups: vec![0] };
        let fh = engine.open(inode, 0, &ctx).unwrap(); // O_RDONLY, no direct-read view.
        let incarnation = engine.handle_incarnation(&fh).unwrap();
        assert!(shared.hosted_view(inode).unwrap().is_none());
        {
            let owner = shared.borrow();
            let expected = {
                let mut arc = owner.filesystem.inode_cache.borrow_mut();
                let expected = FileContentIdentity::from(&arc.get(inode).expect("OPEN refilled ARC").inode);
                arc.remove(inode);
                assert!(arc.get(inode).is_none());
                expected
            };
            // No installed view and no ARC entry. Exercise the same hosted
            // miss installer the receiver calls, without a provider process.
            let (_, view) = shared.install_hosted_view(&owner, inode, None).unwrap()
                .expect("the live namespace supplies clean identity after ARC eviction");
            assert_eq!(view.file, expected);
            assert!(owner.filesystem.inode_cache.borrow_mut().get(inode).is_none(),
                "the receiver did not refill the inode cache");
        }
        assert_eq!(engine.handle_incarnation(&fh).unwrap(), incarnation);
        engine.release(&fh).unwrap();
    }
}
