// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use super::host_checkpoint::AppendExclusion;

// Captured once per physical member, not per file or requested edge.
// A weak announcement shares the writer's name/range witness without
// retaining a terminal job, old history snapshot or descriptor per key.
struct MemberView {
    owner: Arc<RawMutationGate>,
    history: Arc<RwLock<StoreHistory>>,
    retired: Arc<RwLock<BTreeSet<u64>>>,
    cut: RwLock<MemberCut>,
}

#[derive(Default)]
enum MemberCut {
    #[default]
    Settled,
    Draft,
    Append(std::sync::Weak<AppendExclusion>),
}

type Pair = (ObjectLocation, ObjectLocation);

/// Lookup can nominate a pair only from the captured generation. A
/// recheck is evidence about previously bound locations, never a new
/// nomination. In particular it cannot return replacement locations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostedWitness { Current, Pending, Changed, Excluded }

pub(crate) enum HostedPair {
    Current((ObjectLocation, ObjectLocation)),
    Absent,
    Pending,
    Excluded,
}

pub(super) enum PredecessorPair { Current, Pending, Excluded }

pub(super) fn predecessor_pair(
    hold: &AppendExclusion, key: ObjectKey, receipt: ObjectKey, (payload, copy): (ObjectLocation, ObjectLocation),
    capacity: u64, history: &RwLock<StoreHistory>, retired: &RwLock<BTreeSet<u64>>,
) -> PredecessorPair {
    if key == crate::pool::Pool::canonical_root_key() || !raw_body::allowed_key(key)
        || is_strict_pool_authority_key(key) || crate::is_pool_placement_scan_internal_key(key)
        || hold.keys.contains(&key) || hold.keys.contains(&receipt)
    { return PredecessorPair::Excluded; }
    if payload.key != key || copy.key != receipt || payload.sequence >= copy.sequence
        || copy.sequence >= hold.births.start
    { return PredecessorPair::Excluded; }
    let range = |at: ObjectLocation| {
        LocalObjectStore::validate_indexed_payload_offset(at).ok()?;
        let end = at.record_offset.checked_add(LocalObjectStore::checked_record_total_len_u64(at.payload_len))?;
        (at.segment_id == 0 && at.record_offset >= LocalObjectStore::block_device_data_start()
            && end <= capacity
            && (end <= hold.replay.start || hold.replay.end <= at.record_offset))
            .then_some(at.record_offset..end)
    };
    let Some(body_range) = range(payload) else { return PredecessorPair::Excluded; };
    let Some(copy_range) = range(copy) else { return PredecessorPair::Excluded; };
    if body_range.start < copy_range.end && copy_range.start < body_range.end { return PredecessorPair::Excluded; }
    {
        let Ok(history) = history.try_read() else { return PredecessorPair::Pending; };
        if history.get(&key).and_then(|rows| rows.last()) != Some(&payload)
            || history.get(&receipt).and_then(|rows| rows.last()) != Some(&copy) {
            return PredecessorPair::Excluded;
        }
    }
    let Ok(retired) = retired.try_read() else { return PredecessorPair::Pending; };
    if retired.contains(&payload.sequence) || retired.contains(&copy.sequence) { return PredecessorPair::Excluded; }
    PredecessorPair::Current
}


/// One read-only description pins the Pool guard for all future captures.
/// Do not expose a bare File to a carrier or retain a second import fence.
pub(crate) struct HostedReader {
    file: File,
    guard: std::sync::OnceLock<MemberView>,
}

impl std::fmt::Debug for HostedReader {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("HostedReader").field("bound", &self.guard.get().is_some()).finish_non_exhaustive()
    }
}

impl HostedReader {
    fn new(file: File) -> Arc<Self> {
        Arc::new(Self { file, guard: std::sync::OnceLock::new() })
    }

    pub(super) fn attach(&self, guard: &Arc<RawMutationGate>, store: &LocalObjectStore) -> bool {
        let bound = self.guard.get_or_init(|| MemberView {
            owner: Arc::clone(guard), history: Arc::clone(&store.history),
            retired: Arc::clone(&store.retired_raw_births), cut: RwLock::default(),
        });
        Arc::ptr_eq(&bound.owner, guard) && Arc::ptr_eq(&bound.history, &store.history)
            && Arc::ptr_eq(&bound.retired, &store.retired_raw_births)
    }

    pub(super) fn announce(&self, hold: &Arc<AppendExclusion>) {
        if let Some(bound) = self.guard.get() {
            *bound.cut.write().unwrap() = MemberCut::Append(Arc::downgrade(hold));
        }
    }

    pub(super) fn withdraw(&self, hold: &Arc<AppendExclusion>) {
        if let Some(view) = self.guard.get() {
            let mut cut = view.cut.write().unwrap();
            if matches!(&*cut, MemberCut::Append(current) if current.as_ptr() == Arc::as_ptr(hold)) {
                *cut = MemberCut::Settled;
            }
        }
    }

    pub(super) fn draft(&self) {
        if let Some(view) = self.guard.get() { *view.cut.write().unwrap() = MemberCut::Draft; }
    }

    pub(super) fn announced(&self, hold: &AppendExclusion) -> bool {
        self.guard.get().and_then(|view| view.cut.try_read().ok()).is_some_and(|cut| {
            matches!(&*cut, MemberCut::Append(current) if std::ptr::eq(current.as_ptr(), hold))
        })
    }

    fn settled(&self) -> bool {
        self.guard.get().and_then(|view| view.cut.try_read().ok())
            .is_some_and(|cut| matches!(*cut, MemberCut::Settled))
    }

    pub(super) fn finish_draft(&self) {
        if let Some(view) = self.guard.get() {
            let mut cut = view.cut.write().unwrap();
            if matches!(*cut, MemberCut::Draft) { *cut = MemberCut::Settled; }
        }
    }

    pub(crate) fn loan(&self, host: &crate::host_io::HostIo) -> Result<&File> {
        self.guard.get().ok_or(StoreError::InvalidOptions {
            reason: "hosted member not bound to a Pool",
        })?.owner.require_host(host)?;
        Ok(&self.file)
    }

    #[cfg(test)]
    pub(super) fn test_file(&self) -> &File { &self.file }
}

// Linux dup does not reduce access rights. Capture a read-only description
// of the already-bound member at Store open, never by its mutable backing
// name. Neither the request path nor the worker opens a member pathname.
pub(super) fn retain_reader(member: &File) -> Option<Arc<HostedReader>> {
    use rustix::fs::{fcntl_getfl, OFlags};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    let flags = fcntl_getfl(member).ok()?;
    if !flags.intersects(OFlags::WRONLY | OFlags::RDWR | OFlags::PATH | OFlags::DIRECT | OFlags::APPEND) {
        return member.try_clone().ok().map(HostedReader::new);
    }
    let read = File::open(format!("/proc/self/fd/{}", member.as_raw_fd())).ok()?;
    let (a, b) = (member.metadata().ok()?, read.metadata().ok()?);
    (a.dev() == b.dev() && a.ino() == b.ino() && a.rdev() == b.rdev())
        .then(|| HostedReader::new(read))
}

impl LocalObjectStore {
    pub(super) fn can_read_hosted_predecessor(&self) -> bool {
        self.raw_checkpoint_authority_context_ready() && self.raw_checkpoint_authority_clean()
            && self.dead_object_reclaim_pending_removals.is_empty()
            && self.dead_object_reclaim_pending_upsert_record_bytes == 0 && self.space_book.dirty_count() == 0
    }

    /// Only a nomination. Every edge still has to resolve to a disjoint
    /// pair on the same live member; this does not widen ordinary evidence.
    pub(crate) fn hosted_read_slots_available(&self) -> bool {
        let Some(reader) = &self.hosted_read_file else { return false; };
        let parked = self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| gate.changing_read_view());
        self.prepublication_append_start.is_none() && !self.raw_span_transition_uncertain
            && self.raw_receipt_selection.is_some_and(|selection| !selection.needs_repair())
            && if parked {
                self.can_read_hosted_predecessor() && self.hosted_prior_exclusion().is_some_and(|hold| reader.announced(hold))
            } else { !self.prepublication_tail_verification_deferred && reader.settled() }
    }

    pub(crate) fn hosted_mirror_read_source(&self) -> Result<Option<RawReadSource>> {
        if !self.hosted_read_slots_available() {
            return Ok(None);
        }
        Ok(self.raw_read_source()?.filter(|source| source.hosted_file.is_some()))
    }

    /// Owner-side birth sampling for delivery uses the same member cut as
    /// a cached source. Ordinary proofs do not use this exception.
    pub(crate) fn hosted_selected_evidence(&self, key: ObjectKey) -> Option<(ObjectLocation, ObjectLocation)> {
        if !self.hosted_read_slots_available() { return None; }
        if self.pool_raw_mutation_allowed.as_ref()?.changing_read_view() {
            return self.hosted_prior_evidence_locations(key);
        }
        let pair = self.raw_evidence_locations(key, crate::pool::placement_receipt_object_key(key))?;
        let retired = self.retired_raw_births.try_read().ok()?;
        (!retired.contains(&pair.0.sequence) && !retired.contains(&pair.1.sequence)).then_some(pair)
    }
}

impl RawReadSource {
    fn read_epoch(&self) -> u64 {
        self.generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK
    }

    pub(crate) fn generation_current(&self) -> bool { self.read_epoch() == self.expected }

    /// Check the exact file and pin used at admission, not just another
    /// lease with the same numeric generation. A parked pin proves nothing.
    pub(crate) fn holds(&self, lease: &RawReadLease) -> bool {
        lease.held && lease.expected == self.expected && Arc::ptr_eq(&lease.generation, &self.generation)
            && Arc::ptr_eq(&lease.current_file, &self.file)
    }

    /// Rejoin only known births. The caller either still holds the exact
    /// loan or already has sealed bytes and will not issue any physical I/O.
    pub(crate) fn confirm_hosted(&self, primary: Pair, other: Option<Pair>) -> Result<HostedWitness> {
        use HostedWitness::*;
        let keys = |pair: Pair| (pair.0.key, crate::pool::placement_receipt_object_key(pair.0.key));
        let (first, next) = self.sample(self.read_epoch(), keys(primary), other.map(keys))?;
        let compare = |observed, expected| match observed {
            HostedPair::Current(pair) if pair == expected => Current,
            HostedPair::Pending => Pending,
            HostedPair::Excluded => Excluded,
            HostedPair::Absent | HostedPair::Current(_) => Changed,
        };
        Ok(match (compare(first, primary), other, next) {
            (Current, Some(expected), Some(pair)) => compare(pair, expected),
            (Current, Some(_), None) => Changed,
            (status, _, _) => status,
        })
    }

    /// A walk may cross an install between verifying a node and following
    /// its authenticated edge. Requalify the root on the new cut *with*
    /// the child. No fresh unanchored lookup through the old capture.
    pub(crate) fn hosted_descendant(&self, lease: &RawReadLease, root: Pair, key: ObjectKey) -> Result<HostedPair> {
        if !self.holds(lease) { return Err(StoreError::InvalidOptions { reason: "unheld hosted map reader" }); }
        let keys = |key| (key, crate::pool::placement_receipt_object_key(key));
        let epoch = self.read_epoch();
        if epoch == self.expected { return Ok(self.sample(epoch, keys(key), None)?.0); }
        let (parent, child) = self.sample(epoch, keys(root.0.key), Some(keys(key)))?;
        Ok(match parent {
            HostedPair::Current(pair) if pair == root => child.unwrap_or(HostedPair::Absent),
            HostedPair::Current(_) => HostedPair::Absent,
            status => status,
        })
    }

    pub(crate) fn hosted_pair(&self, key: ObjectKey, receipt: ObjectKey) -> Result<HostedPair> {
        Ok(self.hosted_pairs((key, receipt), None)?.0)
    }

    /// An optional dependency shares the primary's cut, generation and
    /// index. Never probe a missing parent's child, and never let a
    /// contended observation stand in for an absent object.
    pub(crate) fn hosted_pairs(&self, primary: (ObjectKey, ObjectKey), other: Option<(ObjectKey, ObjectKey)>)
        -> Result<(HostedPair, Option<HostedPair>)>
    {
        self.sample(self.expected, primary, other)
    }

    fn sample(&self, epoch: u64, primary: (ObjectKey, ObjectKey), other: Option<(ObjectKey, ObjectKey)>)
        -> Result<(HostedPair, Option<HostedPair>)>
    {
        use std::sync::TryLockError;
        let invalid = || StoreError::InvalidOptions { reason: "hosted member view requires reopen" };
        let Some(view) = self.hosted_file.as_ref().and_then(|reader| reader.guard.get()) else {
            return Err(invalid());
        };
        // Take the cut before the index. Draft publication and withdrawal
        // never hold either index/history guard while changing this cut.
        let cut = match view.cut.try_read() {
            Ok(cut) => cut,
            Err(TryLockError::WouldBlock) => return Ok((HostedPair::Pending, None)),
            Err(TryLockError::Poisoned(_)) => return Err(invalid()),
        };
        if view.owner.transition_requires_reopen() { return Err(invalid()); }
        let parked = view.owner.changing_read_view();
        let hold = match (&*cut, parked) {
            (MemberCut::Draft, _) | (MemberCut::Settled, true) => return Ok((HostedPair::Pending, None)),
            (MemberCut::Append(hold), true) => {
                let Some(hold) = hold.upgrade().filter(|hold| hold.readable_at(epoch)) else {
                    return Ok((HostedPair::Pending, None));
                };
                Some(hold)
            }
            (MemberCut::Append(_), false) => return Ok((HostedPair::Pending, None)),
            (MemberCut::Settled, false) => None,
        };
        let index = match self.index.try_read() {
            Ok(index) => index,
            Err(TryLockError::WouldBlock) => return Ok((HostedPair::Pending, None)),
            Err(TryLockError::Poisoned(_)) => return Err(invalid()),
        };
        let retired = if hold.is_none() {
            match view.retired.try_read() {
                Ok(retired) => Some(retired),
                Err(TryLockError::WouldBlock) => return Ok((HostedPair::Pending, None)),
                Err(TryLockError::Poisoned(_)) => return Err(invalid()),
            }
        } else { None };
        let lookup = |(key, receipt)| {
            let pair = index.get(&key).zip(index.get(&receipt))
                .filter(|(payload, copy)| payload.sequence < copy.sequence)
                .map(|(&payload, &copy)| (payload, copy));
            let Some(pair) = pair else { return if parked { HostedPair::Excluded } else { HostedPair::Absent }; };
            if let Some(hold) = &hold {
                match predecessor_pair(hold, key, receipt, pair, self.data_end, &view.history, &view.retired) {
                    PredecessorPair::Excluded => return HostedPair::Excluded,
                    PredecessorPair::Pending => return HostedPair::Pending,
                    PredecessorPair::Current => (),
                }
            } else if let Some(retired) = &retired {
                if retired.contains(&pair.0.sequence) || retired.contains(&pair.1.sequence) { return HostedPair::Absent; }
            }
            HostedPair::Current(pair)
        };
        let first = lookup(primary);
        let second = if matches!(first, HostedPair::Current(_)) { other.map(lookup) } else { None };
        if view.owner.transition_requires_reopen() { return Err(invalid()); }
        if hold.is_some_and(|hold| !hold.readable_at(epoch) || !view.owner.allows_mutation())
            || view.owner.changing_read_view() != parked || self.read_epoch() != epoch
        { return Ok((HostedPair::Pending, None)); }
        Ok((first, second))
    }
}

impl RawReadLease {
    pub(crate) fn hosted_range(&self, at: ObjectLocation) -> Option<(u64, usize)> {
        debug_assert!(self.held);
        checked_range(at, self.data_end)
    }

    /// Capture after the terminal member reply. A worker can check the
    /// returned bytes, but cannot repeat the read or release a pin.
    pub(crate) fn frame_bounds(&self) -> FrameBounds {
        assert!(self.held, "hosted verification requires a live read generation");
        FrameBounds { path: Arc::clone(&self.path), data_end: self.data_end }
    }

    /// Leaving the charged counter behind prevents physical reuse for the
    /// rest of this import. The worker's copy of the import claim prevents
    /// takeover while it still has access. No pathname or File is leaked.
    pub(crate) fn abandon_hosted_pin(&mut self) {
        self.held = false;
    }
}

pub(crate) const CHECKPOINT_RECEIPT_LIMIT: usize = 4096;

/// No member descriptor, mutable index or positioning authority.
pub(crate) struct FrameBounds<P = Arc<PathBuf>> {
    path: P,
    data_end: u64,
}

impl LocalObjectStore {
    pub(super) fn checkpoint_member(&self, host: &crate::host_io::HostIo) -> Result<(&File, FrameBounds<&PathBuf>)> {
        let invalid = || StoreError::InvalidOptions { reason: "missing checkpoint member evidence" };
        let data_end = self.raw_member_geometry.ok_or_else(invalid)?.data_end;
        let file = self.hosted_read_file.as_ref().ok_or_else(invalid)?.loan(host)?;
        Ok((file, FrameBounds { path: &self.root, data_end }))
    }

    /// A publisher controls the entire cut, so it can borrow the path
    /// during verification. The worker only receives the read-only loan.
    pub(crate) fn checkpoint_view(&self, host: &crate::host_io::HostIo, key: ObjectKey, copy: ObjectKey)
        -> Result<(&File, FrameBounds<&PathBuf>, Pair, [LeasedRawRecord; 2])>
    {
        let invalid = || StoreError::InvalidOptions { reason: "missing checkpoint member evidence" };
        let (file, bounds) = self.checkpoint_member(host)?;
        let payload = self.leased_raw_record(key).ok_or_else(invalid)?;
        let receipt = self.leased_raw_record(copy).ok_or_else(invalid)?;
        let pair = (payload.location, receipt.location);
        let retired = self.retired_raw_births.read().map_err(|_| invalid())?;
        if self.raw_span_transition_uncertain || self.raw_span.is_none() || !self.replicas.is_empty()
            || pair.0.sequence >= pair.1.sequence || retired.contains(&pair.0.sequence)
            || retired.contains(&pair.1.sequence) || pair.1.payload_len > CHECKPOINT_RECEIPT_LIMIT as u64
        { return Err(invalid()); }
        Ok((file, bounds, pair, [payload, receipt]))
    }
}

impl<P: std::ops::Deref<Target = PathBuf>> FrameBounds<P> {
    pub(crate) fn hosted_range(&self, at: ObjectLocation) -> Option<(u64, usize)> {
        checked_range(at, self.data_end)
    }

    pub(crate) fn verify_hosted_frame<'a>(
        &self, at: ObjectLocation, frame: &'a [u8], selected: Option<&LeasedRawRecord>,
    ) -> Result<(&'a [u8], IntegrityDigest64)> {
        let invalid = || StoreError::CorruptHeader {
            segment_id: at.segment_id, offset: at.record_offset,
            reason: "hosted member frame is not the exact indexed plain record",
        };
        if let Some(record) = selected {
            if !record.is_at(at) || self.hosted_range(at).map(|(_, n)| n) != Some(frame.len()) {
                return Err(invalid());
            }
        }
        let (header_bytes, tail) = frame.split_at_checked(RECORD_HEADER_LEN).ok_or_else(invalid)?;
        let header_bytes = header_bytes.try_into().map_err(|_| invalid())?;
        let (header, range) = LocalObjectStore::decode_indexed_raw_header(
            header_bytes, at, self.data_end, RawFrameFormat::PoolCurrent,
        )?;
        validate_location_header(at, header)?;
        if header.compression_algorithm != 0 || range.end_offset - at.record_offset != frame.len() as u64 {
            return Err(invalid());
        }
        let (payload, mut trailer) = tail.split_at_checked(at.payload_len as usize).ok_or_else(invalid)?;
        verify_stored_record_tail(
            &mut trailer, self.path.as_path(), at.segment_id, header, header_bytes, range, payload, Some(at),
        )?;
        if let Some(record) = selected { record.verify_payload(payload)?; }
        Ok((payload, header.payload_checksum))
    }

}

fn checked_range(at: ObjectLocation, end: u64) -> Option<(u64, usize)> {
    LocalObjectStore::validate_indexed_payload_offset(at).ok()?;
    let len = LocalObjectStore::checked_record_total_len_u64(at.payload_len);
    at.record_offset.checked_add(len).filter(|at| *at <= end)?;
    Some((at.record_offset, usize::try_from(len).ok()?))
}
