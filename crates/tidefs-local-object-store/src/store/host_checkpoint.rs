// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Funded append in the current raw window. No span selection, selector
//! repair, sidecar flush or retirement work is part of this grant.
use super::*;
use crate::host_io::{Barrier, HostIo, Image, MemberReads, Offer, Pending};
use std::ops::Range;

/// While the owner holds staging custody, place each existing wire frame
/// directly in the eventual transfer image. The final zero stop is the
/// untouched suffix of a new, exactly sized file. No mutable mapping and
/// no second full-frame Vec. No one can post a partially filled image.
#[derive(Debug)]
pub(super) struct Gather {
    file: File,
    start: u64,
    written: u64,
    limit: u64,
}

impl Gather {
    fn new(start: u64, limit: u64, path: &std::path::Path) -> Result<Self> {
        let len = limit.checked_add(RECORD_HEADER_LEN_U64)
            .filter(|&n| n <= crate::host_io::MAX_IMAGE as u64).ok_or_else(invalid)?;
        let file = Image::empty().map_err(|error| io_error("create host append image", path, error))?;
        file.set_len(len).map_err(|error| io_error("size host append image", path, error))?;
        Ok(Self { file, start, written: 0, limit })
    }

    pub(super) fn tail(&self, start: u64) -> Option<u64> {
        if start != self.start { return None; }
        start.checked_add(self.written)
    }

    pub(super) fn push(&mut self, offset: u64, len: usize, frame: &EncodedRecordFrame<'_>, path: &std::path::Path)
        -> Result<()>
    {
        let next = self.written.checked_add(len as u64).filter(|&end| end <= self.limit).ok_or_else(invalid)?;
        if self.tail(self.start) != Some(offset) { return Err(invalid()); }
        let written = rustix::io::pwritev(&self.file, &frame.slices(), self.written)
            .map_err(|error| io_error("gather hosted frame", path, error.into()))?;
        if written != len { return Err(invalid()); }
        self.written = next;
        Ok(())
    }

    fn seal(self, path: &std::path::Path) -> Result<Image> {
        if self.written != self.limit { return Err(invalid()); }
        Image::seal(&self.file).and_then(|()| Image::open(self.file, self.limit as usize + RECORD_HEADER_LEN))
            .map_err(|error| io_error("seal hosted raw append", path, error))
    }
}

// Three file objects (six physical records) cover the common file close.
// This is an allocation threshold, not a limit on pre-existing carriers.
const INLINE_APPEND_NAMES: usize = 6;

#[derive(Debug)]
pub(super) enum AppendNames {
    Inline { len: usize, keys: [ObjectKey; INLINE_APPEND_NAMES] },
    Heap(Vec<ObjectKey>),
}

impl AppendNames {
    fn with_capacity(len: usize) -> Self {
        if len <= INLINE_APPEND_NAMES {
            Self::Inline { len: 0, keys: [ObjectKey::from_bytes32([0; 32]); INLINE_APPEND_NAMES] }
        } else {
            Self::Heap(Vec::with_capacity(len))
        }
    }

    fn push(&mut self, key: ObjectKey) {
        match self {
            Self::Inline { len, keys } if *len < INLINE_APPEND_NAMES => {
                keys[*len] = key;
                *len += 1;
            }
            Self::Inline { keys, .. } => {
                let mut heap = Vec::with_capacity(INLINE_APPEND_NAMES * 2);
                heap.extend_from_slice(keys);
                heap.push(key);
                *self = Self::Heap(heap);
            }
            Self::Heap(keys) => keys.push(key),
        }
    }

    fn unique(&self) -> bool {
        let keys: &[ObjectKey] = self;
        if keys.len() <= INLINE_APPEND_NAMES {
            return keys.iter().enumerate().all(|(i, key)| !keys[..i].contains(key));
        }
        // Only uncommon larger batches use a temporary index, not a
        // second owner of names or one allocation per tree node.
        let mut order: Vec<_> = (0..keys.len()).collect();
        order.sort_unstable_by(|&a, &b| keys[a].cmp(&keys[b]));
        order.windows(2).all(|pair| keys[pair[0]] != keys[pair[1]])
    }
}

impl std::ops::Deref for AppendNames {
    type Target = [ObjectKey];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Inline { len, keys } => &keys[..*len],
            Self::Heap(keys) => keys,
        }
    }
}

type FilePair<'a> = (ObjectKey, &'a [u8], &'a [u8]);
type AppendRecord<'a> = (ObjectKey, &'a [u8]);

/// The same borrowed payload and exact name, in body/receipt order, for
/// byte pricing, gathering and sealed readback.
#[derive(Clone, Copy)]
struct AppendRecords<'a> {
    pairs: &'a [FilePair<'a>],
    names: &'a [ObjectKey],
    tail: &'a [AppendRecord<'a>],
}

impl<'a> AppendRecords<'a> {
    fn len(self) -> usize { self.pairs.len() * 2 + self.tail.len() }

    fn at(self, i: usize) -> AppendRecord<'a> {
        let pair_end = self.pairs.len() * 2;
        let payload = if i >= pair_end {
            self.tail[i - pair_end].1
        } else {
            let (_, body, receipt) = self.pairs[i / 2];
            if i % 2 == 0 { body } else { receipt }
        };
        (self.names[i], payload)
    }

    fn iter(self) -> impl ExactSizeIterator<Item = AppendRecord<'a>> {
        (0..self.len()).map(move |i| self.at(i))
    }

    fn exact_bytes(self) -> Option<u64> {
        self.iter().try_fold(0u64, |sum, (_, bytes)| {
            sum.checked_add(LocalObjectStore::checked_record_total_len_u64(bytes.len() as u64))
        })
    }
}

/// A claim on an exact hosted append, not an inventory selector grant.
#[derive(Debug)]
pub(super) struct AppendExclusion {
    span: raw_span::Active,
    receipt_selection: raw_receipt_selection::Selection,
    generation: u64,
    pub(super) replay: Range<u64>,
    pub(super) births: Range<u64>,
    pub(super) keys: AppendNames,
    pub(super) has_prior_body: bool,
    read_phase: std::sync::atomic::AtomicU8,
}

const APPEND_STAGED: u8 = 0;
const APPEND_SENDING: u8 = 1;
const APPEND_POSTED: u8 = 2;
const APPEND_WITHDRAWN: u8 = 3;
// Exact reserved mate of an already posted selection. The old pair can
// be verified; this is neither a send witness nor an allocation right.
const APPEND_RESERVED: u8 = 4;

impl AppendExclusion {
    pub(super) fn readable_at(&self, generation: u64) -> bool {
        self.generation == generation && matches!(self.read_phase.load(Ordering::Acquire), APPEND_POSTED | APPEND_RESERVED)
    }

    fn reserve_peer(&self, first: &Self) -> Result<()> {
        if !first.posted() || self.read_phase.compare_exchange(
            APPEND_STAGED, APPEND_RESERVED, Ordering::AcqRel, Ordering::Acquire,
        ).is_err() { return Err(invalid()); }
        Ok(())
    }

    fn posted(&self) -> bool { self.read_phase.load(Ordering::Acquire) == APPEND_POSTED }

    fn start_send(&self) -> bool {
        let phase = self.read_phase.load(Ordering::Acquire);
        matches!(phase, APPEND_STAGED | APPEND_RESERVED)
            && self.read_phase.compare_exchange(phase, APPEND_SENDING, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn confirm_send(&self) { self.read_phase.store(APPEND_POSTED, Ordering::Release); }

    fn withdraw_read(&self) { self.read_phase.store(APPEND_WITHDRAWN, Ordering::Release); }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EmptyStop {
    member: BlockStoreIdentity,
    epoch: u64,
    start: u64,
    end: u64,
}

impl EmptyStop {
    pub(super) fn for_span(span: raw_span::Active) -> Self {
        Self { member: span.identity(), epoch: span.epoch(), start: span.start, end: span.end }
    }
}

struct StagedPut {
    previous: Option<ObjectLocation>,
    history_tip: Option<ObjectLocation>,
    next: ObjectLocation,
    checksum: Option<ObjectDigest>,
}

struct HostAppend {
    file: File,
    span: raw_span::Active,
    generation: u64,
    start: u64,
    end: u64,
    next: u64,
    image: Image,
    puts: Vec<StagedPut>,
    visible: usize,
    written: bool,
}

/// Staging temporarily uses the Store append writer; retain its bounded
/// suffix here while the old cursor and all live/history slots stay visible.
struct HeldPrefix {
    first: u64,
    prior_digest_count: usize,
    digests: Vec<ProductionIntegrityDigest>,
    prior_write_count: u64,
    next_write_count: u64,
    prior_fault_bytes: u64,
    next_fault_bytes: u64,
    prior_io_admitted: bool,
}

pub(crate) struct RawHostCheckpoint {
    append: HostAppend,
    receipt: ObjectLocation,
    witness: raw_receipt_selection::WrittenWitness,
    exclusion: Arc<AppendExclusion>,
    prior_body: Option<RawPriorBody>,
    reclaim: Option<HostPendingReclaim>,
    handoff: Option<HostFinalReclaim>,
}

struct HostPendingReclaim {
    entry: DeadObjectEntry,
    location: ObjectLocation,
    sealed: bool,
}

struct HostFinalReclaim {
    entry: DeadObjectEntry,
    put: StagedPut,
    selection: raw_receipt_selection::Selection,
    exclusion: Arc<AppendExclusion>,
    image: Image,
    barrier: Option<Barrier>,
    joined: bool,
}

/// The ordinary immutable pair has no selector write. The original owner
/// must collect its protected barrier before making the pair visible.
#[must_use = "join the exact hosted prefix or fence its Pool"]
pub(crate) struct RawHostPrefix {
    owner: Arc<RawMutationGate>,
    append: HostAppend,
    held: HeldPrefix,
    exclusion: Arc<AppendExclusion>,
    joined: bool,
}

/// Weak identity of the *one* posted ordinary append. It grants no
/// ownership of its address interval, replay window or selector.
#[derive(Clone, Debug)]
pub(crate) struct PrefixKey(std::sync::Weak<AppendExclusion>);

/// A checked no-write prefix. It still fences if dropped before its owner
/// withdraws the staged hold. The Pool checks every member before doing so.
pub(crate) struct UnwrittenHostPrefix(RawHostPrefix, bool);

impl RawHostPrefix {
    pub(crate) fn prefix_key(&self) -> PrefixKey { PrefixKey(Arc::downgrade(&self.exclusion)) }
}

impl LocalObjectStore {
    pub(crate) fn current_prefix(&self, key: &PrefixKey) -> bool {
        let Some(posted) = key.0.upgrade() else { return false; };
        self.host_prefix_exclusion().is_some_and(|active| std::ptr::eq(active, posted.as_ref()))
    }
}

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "hosted raw prefix lost its exact append or selector" }
}

impl HostAppend {
    fn post(&self, barrier: Barrier, offer: Offer, path: &Path) -> Result<Pending> {
        barrier.post_witness(offer, &self.file, Some((self.start, &self.image)))
            .map_err(|error| io_error("post protected raw append barrier", path, error))
    }
}

impl RawHostCheckpoint {
    /// All checkpoint exclusions have been installed and the first prepare
    /// is in flight. Reads still check each member's exact predecessor.
    pub(crate) fn reserve_peers(group: &[Self]) -> Result<()> {
        let Some((first, rest)) = group.split_first() else { return Err(invalid()); };
        for peer in rest { peer.exclusion.reserve_peer(&first.exclusion)?; }
        Ok(())
    }

    pub(crate) fn birth(&self) -> u64 { self.receipt.sequence }

    pub(crate) fn post_handoff(&mut self, offer: Offer, path: &Path) -> Result<Pending> {
        let final_row = self.handoff.as_mut().ok_or_else(invalid)?;
        final_row.barrier.take().ok_or_else(invalid)?
            .post_witness(offer, &self.append.file, Some((self.append.end, &final_row.image)))
            .map_err(|error| io_error("post protected mirror full handoff", path, error))
    }

    pub(crate) fn barrier(&self, prepare: bool, full: bool, path: &Path) -> Result<Barrier> {
        self.witness.hosted_barrier(prepare, full, self.append.start, &[0; RECORD_HEADER_LEN], path)
    }

    pub(crate) fn post(&self, barrier: Barrier, offer: Offer, path: &Path) -> Result<Pending> {
        if self.prior_body.as_ref().is_some_and(|prior| !prior.bound()) { return Err(invalid()); }
        // The later selector post reuses this member's prepare. Its
        // first send alone consumes the staged or paired reservation.
        if !self.exclusion.posted() && !self.exclusion.start_send() { return Err(invalid()); }
        let pending = self.append.post(barrier, offer, path)?;
        self.exclusion.confirm_send();
        Ok(pending)
    }
}

// Only the selected dependencies can live outside the gathered append.
// Capture their exact positions *and* births at transfer. The frame reader
// will also check the installed index, key, length, format and integrity.
pub(crate) type ReadbackSlots = [[(u64, u64); 2]; 2];

pub(crate) const SPAN_COPIES: [u64; 2] = [raw_span::SELECTOR, raw_span::SELECTOR + raw_span::ALIGN];
const SPAN_BYTES: usize = SPAN_COPIES.len() * raw_span_wire::SELECTOR_LEN;
const CHOICE_BYTES: usize = raw_receipt_wire::OFFSETS.len() * raw_receipt_wire::LEN;

impl LocalObjectStore {
    /// Clean pre-staging refusal for an unavailable reader or a semantic
    /// closure too large for this single retained port. The typed root is
    /// a dependency of this very append. The table must already be visible.
    pub(crate) fn fits_checkpoint_return(&self, host: &HostIo,
        pair: Option<(usize, ObjectKey)>) -> Result<bool>
    {
        if self.hosted_read_file.is_none() { return Ok(false); }
        self.checkpoint_member(host)?;
        let mut bytes = SPAN_BYTES + CHOICE_BYTES;
        let mut add = |len| bytes = bytes.saturating_add(Self::checked_record_total_len_u64(len) as usize);
        add(64);
        add(CHECKPOINT_RECEIPT_LIMIT as u64);
        if let Some((root, table)) = pair {
            let (_, _, (body, wire), _) = self.checkpoint_view(host, table, crate::pool::placement_receipt_object_key(table))?;
            add(root as u64);
            add(CHECKPOINT_RECEIPT_LIMIT as u64);
            add(body.payload_len);
            add(wire.payload_len);
        }
        Ok(bytes <= crate::host_io::MAX_IMAGE)
    }

    /// Issue only after the actual barrier terminal, never from a cached
    /// observation of a previous root. No member metadata I/O in this turn.
    pub(crate) fn observe_checkpoint(&self, host: &HostIo, job: &RawHostCheckpoint, offer: Offer,
        chosen: bool, pairs: Option<([ObjectKey; 2], &mut ReadbackSlots)>) -> Result<(Pending, (u64, u64))>
    {
        let (file, bounds) = self.checkpoint_member(host)?;
        let marker = self.index_location(&crate::pool_receipt_generation_high_water_key())
            .filter(|row| row.payload_len == 64).ok_or_else(invalid)?;
        let mut reads = MemberReads::new();
        let mut frame = |at| reads.push(bounds.hosted_range(at).ok_or_else(invalid)?, true)
            .map_err(|error| io_error("frame outside checkpoint return grant", &self.root, error));
        if let Some((keys, positions)) = pairs {
            for (key, slots) in keys.into_iter().zip(positions) {
                for (name, slot) in [key, crate::pool::placement_receipt_object_key(key)].into_iter().zip(slots) {
                    let at = job.append.puts[..job.append.visible].iter().find(|row| row.next.key == name)
                        .map(|row| row.next).or_else(|| self.index_location(&name)).ok_or_else(invalid)?;
                    frame(at)?;
                    *slot = (at.record_offset, at.sequence);
                }
            }
        }
        if chosen { frame(job.receipt)?; }
        frame(marker)?;
        let mut control = |offset, len| reads.push((offset, len), false)
            .map_err(|error| io_error("selector outside checkpoint return grant", &self.root, error));
        for at in SPAN_COPIES { control(at, raw_span_wire::SELECTOR_LEN)?; }
        if chosen {
            for at in raw_receipt_wire::OFFSETS { control(at, raw_receipt_wire::LEN)?; }
        }
        let pending = reads.post(offer, file).map_err(|error| io_error("post checkpoint observation", &self.root, error))?;
        Ok((pending, (marker.record_offset, marker.sequence)))
    }

    /// Peel the fixed controls from the end. Any remaining prefix belongs
    /// to the semantic owner and must be consumed under the same port.
    pub(crate) fn check_checkpoint_return<'a>(&self, host: &HostIo, job: &RawHostCheckpoint,
        chosen: bool, position: (u64, u64), image: &'a [u8]) -> Result<(&'a [u8], Option<&'a [u8]>, usize)>
    {
        fn pop<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
            let (remaining, bytes) = input.split_at(input.len().checked_sub(len).ok_or_else(invalid)?);
            *input = remaining;
            Ok(bytes)
        }
        let mut input = image;
        if chosen {
            let choice = job.witness.hosted_successor();
            if !pop(&mut input, CHOICE_BYTES)?.chunks_exact(choice.len()).all(|bytes| bytes == choice) {
                return Err(StoreError::InvalidOptions { reason: raw_receipt_selection::CHECKPOINT_RECEIPT_SELECTION_CHANGED });
            }
        }
        let span = job.append.span;
        let expected = span.selector().encode(span.identity());
        if !pop(&mut input, SPAN_BYTES)?.chunks_exact(expected.len()).all(|bytes| bytes == expected) {
            return Err(StoreError::InvalidOptions { reason: raw_span::CHECKPOINT_PREDECESSOR_CHANGED });
        }
        let (_, bounds) = self.checkpoint_member(host)?;
        let marker = self.leased_raw_record(crate::pool_receipt_generation_high_water_key()).ok_or_else(invalid)?;
        let at = marker.location;
        if at.payload_len != 64 || position != (at.record_offset, at.sequence) { return Err(invalid()); }
        let (_, len) = bounds.hosted_range(at).ok_or_else(invalid)?;
        let (ceiling, _) = bounds.verify_hosted_frame(at, pop(&mut input, len)?, Some(&marker))?;
        let receipt = if chosen {
            let (_, n) = bounds.hosted_range(job.receipt).ok_or_else(invalid)?;
            let actual = pop(&mut input, n)?;
            let start = usize::try_from(job.receipt.record_offset.checked_sub(job.append.start).ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            // Exact wire equality with the sealed production encoding,
            // including the header bound to this birth, not just its key.
            if job.append.image.get(start..).and_then(|bytes| bytes.get(..n)) != Some(actual) { return Err(invalid()); }
            Some(bounds.verify_hosted_frame(job.receipt, actual, None)?.0)
        } else { None };
        Ok((ceiling, receipt, input.len()))
    }

    pub(crate) fn installed_host_receipt(&self, job: &RawHostCheckpoint) -> bool {
        self.index_location(&job.receipt.key) == Some(job.receipt)
    }
}

impl Drop for RawHostCheckpoint {
    fn drop(&mut self) { self.exclusion.withdraw_read(); }
}

impl RawHostPrefix {
    pub(crate) fn reserve_peer(&self, first: &Self) -> Result<()> {
        if !Arc::ptr_eq(&self.owner, &first.owner) || !self.owner.host_selecting()
            || !self.owner.allows_mutation() { return Err(invalid()); }
        self.exclusion.reserve_peer(&first.exclusion)
    }

    pub(crate) fn post(&self, offer: Offer, path: &Path) -> Result<Pending> {
        let result = (|| {
            if !self.owner.host_selecting() || !self.owner.allows_mutation()
                || !self.exclusion.start_send()
            {
                return Err(invalid());
            }
            let span = self.append.span;
            let selected = span.selector().encode(span.identity());
            let witnesses = [(raw_span::SELECTOR, selected.as_slice()),
                (raw_span::SELECTOR + raw_span::ALIGN, selected.as_slice())];
            let zero = [0; RECORD_HEADER_LEN];
            let before = [witnesses[0], witnesses[1], (self.append.start, zero.as_slice())];
            // The prepare image is the only write. Span copies are read-only
            // predecessor/successor checks in this same provider turn.
            let barrier = Barrier::prepare(&before, &[], &witnesses)
                .map_err(|error| io_error("seal protected raw prefix", path, error))?;
            let pending = self.append.post(barrier, offer, path)?;
            self.exclusion.confirm_send();
            Ok(pending)
        })();
        if result.is_err() { self.owner.fence_transition(); }
        result
    }

}

impl Drop for RawHostPrefix {
    fn drop(&mut self) {
        self.exclusion.withdraw_read();
        if !self.joined { self.owner.fence_transition(); }
    }
}

impl LocalObjectStore {
    /// A private quote may match this identity. Only detached placement
    /// may reserve against it, with fresh keys and a disjoint paid range.
    pub(super) fn host_prefix_exclusion(&self) -> Option<&AppendExclusion> {
        let hold = self.hosted_prefix_hold.as_deref()?;
        (self.hosted_checkpoint_hold.is_none()
            && self.host_append_exclusion_current(hold, (hold.replay.start, hold.births.start)))
            .then_some(hold)
    }

    fn host_append_exclusion_current(&self, hold: &AppendExclusion, frontier: (u64, u64)) -> bool {
        let Some(gate) = &self.pool_raw_mutation_allowed else { return false; };
        let Some(span) = self.raw_span else { return false; };
        gate.host_selecting() && gate.allows_mutation() && hold.posted()
            && self.prepublication_tail_verification_deferred && self.prepublication_append_start.is_none()
            && self.prepublication_append_bytes.is_empty() && !self.prepublication_checksums_dirty
            && self.funded_prefix_end.is_none() && self.prepared_receipt_activation.is_none()
            && (self.current_offset, self.next_sequence) == frontier
            && self.raw_receipt_selection == Some(hold.receipt_selection)
            && host_span_matches(span, hold.span)
            && (self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK) == hold.generation
    }

    pub(super) fn hosted_prior_exclusion(&self) -> Option<&AppendExclusion> {
        if self.hosted_prefix_hold.is_some() { return self.host_prefix_exclusion(); }
        let hold = self.hosted_checkpoint_hold.as_deref()?;
        let end = hold.replay.end.checked_sub(RECORD_HEADER_LEN_U64)?;
        self.host_append_exclusion_current(hold, (end, hold.births.end)).then_some(hold)
    }

    /// Quiescence for ordinary append maintenance, not a detached-runway
    /// quote. A mirror can have retained omissions for unrelated names.
    pub(crate) fn hosted_prefix_quiescent(&self) -> bool {
        self.raw_checkpoint_authority_ready()
            && self.raw_span.is_some_and(|span| span.held_workspace().is_none())
            && self.hosted_prefix_hold.is_none() && self.hosted_checkpoint_hold.is_none()
            && self.prepared_receipt_activation.is_none() && self.funded_prefix_end.is_none()
            && self.raw_bodies.ranges().next().is_none() && !self.raw_read_pins_active()
            && self.commit_group.current_is_empty() && !self.intent_log_tx_open
    }

    pub(crate) fn hosted_prefix_stop_due(&self) -> bool {
        self.raw_checkpoint_authority_ready() && self.raw_span.is_some_and(|span| {
            span.held_workspace().is_none() && span.has_empty_checkpoint(self.current_offset)
                && self.hosted_empty_stop != Some(EmptyStop::for_span(span))
        })
    }

    /// Quiescent maintenance path, not a close-time probe. An empty selected
    /// inventory can have stale bytes from an older window at its new stop.
    pub(crate) fn prepare_hosted_empty_stop(&mut self) -> Result<bool> {
        if !self.raw_checkpoint_authority_ready() || self.hosted_prefix_hold.is_some() || self.hosted_checkpoint_hold.is_some()
            || self.ensure_pool_raw_mutation_allowed().is_err()
        { return Ok(false); }
        let Some(span) = self.raw_span else { return Ok(false); };
        if !span.has_empty_checkpoint(self.current_offset) { return Ok(true); }
        let stop = EmptyStop::for_span(span);
        if self.hosted_empty_stop == Some(stop) { return Ok(true); }
        let at = self.current_offset;
        let Some(end) = at.checked_add(RECORD_HEADER_LEN_U64) else { return Ok(false); };
        if end > span.end.min(self.capacity_bytes()) || span.held_workspace().is_some()
            || self.raw_bodies.ranges().any(|held| held.start < end && at < held.end)
        { return Ok(false); }

        let once = RawPositionedIo::SingleAttempt;
        let mut observed = [0; RECORD_HEADER_LEN];
        once.read_at(&self.current_file, &mut observed, at)
            .map_err(|error| io_error("observe hosted empty stop", &self.root, error))?;
        if observed != [0; RECORD_HEADER_LEN] {
            if let Ok(header) = decode_header(&observed, self.current_segment_id, at) {
                if header.raw_window_epoch == span.epoch() && header.sequence == self.next_sequence {
                    return Ok(false);
                }
            }
            // Prove the selected inventory and actual replay before touching
            // stale bytes. Then invalidate old raw sources without racing a
            // pin acquisition. No old live frame can straddle the new stop.
            self.verify_raw_checkpoint_predecessor(span, true, false)?;
            if !self.advance_raw_body_read_generation(false) { return Ok(false); }
            let mut current = [0; RECORD_HEADER_LEN];
            once.read_at(&self.current_file, &mut current, at)
                .map_err(|error| io_error("recheck stale hosted empty stop", &self.root, error))?;
            if current != observed { return Ok(false); }
            let result = (|| {
                once.write_at(&self.current_file, &[0; RECORD_HEADER_LEN], at)
                    .map_err(|error| io_error("initialize hosted empty stop", &self.root, error))?;
                once.sync_data(&self.current_file)
                    .map_err(|error| io_error("sync hosted empty stop", &self.root, error))?;
                span.verify_settled_selectors(&self.current_file, &self.root)?;
                self.verify_raw_receipt_selector()?;
                self.verify_block_device_tail_terminator_with_read(at, once)
            })();
            if result.is_err() { self.fence_raw_checkpoint_predecessor(); }
            result?;
        }
        self.hosted_empty_stop = Some(stop);
        Ok(true)
    }

    fn quiet_host_append_offset(&self, bytes: u64) -> Option<u64> {
        let image = bytes.checked_add(RECORD_HEADER_LEN_U64)?;
        if bytes == 0 || image > crate::host_io::MAX_IMAGE as u64 { return None; }
        self.replacement_stage_offset(bytes).filter(|_| {
            self.requires_append_only_raw_member() && self.funded_prefix_end.is_none()
                && self.hosted_prefix_hold.is_none() && self.hosted_checkpoint_hold.is_none()
                && self.raw_span.is_some_and(|span| !span.has_empty_checkpoint(self.current_offset)
                    || self.hosted_empty_stop == Some(EmptyStop::for_span(span)))
                && self.dead_object_reclaim_pending_removals.is_empty()
                && self.dead_object_reclaim_pending_upsert_record_bytes == 0
                && self.space_book.dirty_count() == 0
        })
    }

    #[cfg(test)]
    pub(crate) fn hosted_checkpoint_offset(&self, bytes: u64) -> Option<u64> {
        self.hosted_checkpoint_offset_with_prior(bytes, None)
    }

    pub(crate) fn hosted_checkpoint_offset_with_prior(&self, bytes: u64, prior: Option<&RawPriorBody>) -> Option<u64> {
        self.quiet_host_append_offset(bytes).filter(|&start| {
            self.raw_span.is_some_and(|span| !span.needs_repair() && span.held_workspace().is_none())
                && self.raw_receipt_selection.is_some_and(|choice| {
                    !choice.needs_repair() && choice.receipt().is_some() && choice.intent().is_none()
                })
                && match prior {
                    Some(prior) => start.checked_add(bytes).and_then(|end| end.checked_add(RECORD_HEADER_LEN_U64))
                        .is_some_and(|end| self.raw_prior_body_disjoint(prior, false, start..end, self.next_sequence, &[])),
                    None => self.raw_bodies.ranges().next().is_none(),
                }
        })
    }

    /// The ordinary prefix changes neither the append window nor the
    /// canonical choice, including when that choice is still virgin.
    pub(crate) fn host_prefix_offset(&self, bytes: u64) -> Option<u64> {
        self.quiet_host_append_offset(bytes).filter(|_| {
            self.pool_raw_mutation_allowed.is_some()
                && self.raw_span.is_some_and(|span| !span.needs_repair() && span.held_workspace().is_none())
                && self.raw_receipt_selection.is_some_and(|choice| {
                    !choice.needs_repair() && choice.intent().is_none()
                })
        })
    }

    pub(crate) fn stage_host_prefix(
        &mut self, start: u64, bytes: u64, first: u64,
        rows: &[(ObjectKey, &[u8], &[u8])],
    ) -> Result<RawHostPrefix> {
        use crate::pool::{Pool, placement_receipt_object_key};
        if rows.is_empty() || self.host_prefix_offset(bytes) != Some(start) || self.next_sequence != first {
            return Err(invalid());
        }
        // The existing image byte limit now bounds the name allocation
        // up front, even if a caller supplied an incorrect quote.
        let quoted = rows.iter().try_fold(0u64, |sum, &(_, body, wire)| {
            sum.checked_add(Self::checked_record_total_len_u64(body.len() as u64))?
                .checked_add(Self::checked_record_total_len_u64(wire.len() as u64))
        });
        if quoted != Some(bytes) { return Err(invalid()); }
        let mut keys = AppendNames::with_capacity(rows.len().checked_mul(2).ok_or_else(invalid)?);
        for &(key, _, _) in rows {
            let receipt = placement_receipt_object_key(key);
            if key == Pool::canonical_root_key() || crate::is_pool_placement_scan_internal_key(key)
                || !self.raw_body_slots_available(key, receipt)
            {
                return Err(invalid());
            }
            keys.push(key);
            keys.push(receipt);
        }
        if !keys.unique() { return Err(invalid()); }
        let expected = AppendRecords { pairs: rows, names: &keys, tail: &[] };
        let owner = Arc::clone(self.pool_raw_mutation_allowed.as_ref().ok_or_else(invalid)?);
        let selection = self.raw_receipt_selection.ok_or_else(invalid)?;
        let prior_digest_count = self.segment_record_digests.len();
        let prior_write_count = self.segment_write_count;
        let prior_fault_bytes = self.enospc_bytes_written;
        let prior_io_admitted = self.prepublication_io_admitted;
        let mut attempted = false;
        let result = self.stage_host_append(start, bytes, first, expected, None, None, &mut attempted);
        if attempted && result.is_err() { self.fence_raw_checkpoint_predecessor(); }
        let (append, _) = result?;
        if self.segment_record_digests.len().checked_sub(prior_digest_count) != Some(expected.len()) {
            self.fence_raw_checkpoint_predecessor();
            return Err(invalid());
        }
        let held = HeldPrefix {
            first, prior_digest_count,
            digests: self.segment_record_digests.split_off(prior_digest_count),
            prior_write_count, next_write_count: self.segment_write_count,
            prior_fault_bytes, next_fault_bytes: self.enospc_bytes_written, prior_io_admitted,
        };
        self.current_offset = start;
        self.next_sequence = first;
        self.segment_write_count = held.prior_write_count;
        self.enospc_bytes_written = held.prior_fault_bytes;
        self.prepublication_io_admitted = held.prior_io_admitted;
        let exclusion = Arc::new(AppendExclusion {
            span: append.span, receipt_selection: selection, generation: append.generation,
            replay: start..append.end + RECORD_HEADER_LEN_U64,
            births: first..append.next, keys,
            has_prior_body: false, read_phase: APPEND_STAGED.into(),
        });
        if let Some(reader) = &self.hosted_read_file { reader.announce(&exclusion); }
        self.hosted_prefix_hold = Some(Arc::clone(&exclusion));
        Ok(RawHostPrefix { owner, append, held, exclusion, joined: false })
    }

    /// Call only after the exact `Pending` returned by `RawHostPrefix::post`
    /// has delivered `Done`. The Pool still holds this same selector turn.
    pub(crate) fn finish_host_prefix(&mut self, mut job: RawHostPrefix) -> Result<()> {
        if !self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &job.owner)) {
            return Err(invalid());
        }
        let result = (|| {
            self.recheck_host_prefix(&job, true)?;
            self.withdraw_hosted_append_read(&job.exclusion);
            self.current_offset = job.append.end;
            self.next_sequence = job.append.next;
            self.segment_write_count = job.held.next_write_count;
            self.enospc_bytes_written = job.held.next_fault_bytes;
            self.segment_record_digests.append(&mut job.held.digests);
            self.join_written_host_append(&mut job.append)?;
            self.last_replicated_write = Some(crate::ReplicatedWriteResult::committed(0, self.replica_quorum()));
            self.publish_host_append(&job.append);
            self.hosted_prefix_hold = None;
            job.joined = true;
            Ok(())
        })();
        if result.is_err() { self.fence_raw_checkpoint_predecessor(); }
        result
    }

    /// A posted leg requires its own terminal no-write witness. An unposted
    /// mirror mate must still be reserved for this turn, not sending.
    pub(crate) fn verify_unwritten_host_prefix(&mut self, job: RawHostPrefix, terminal: Option<&Pending>)
        -> Result<UnwrittenHostPrefix>
    {
        use std::os::unix::fs::MetadataExt;
        match terminal {
            Some(pending) if pending.terminal() && pending.refused_prefix() => {
                job.owner.require_host(pending.issuing_host())?;
            }
            None if job.exclusion.read_phase.load(Ordering::Acquire) == APPEND_RESERVED => (),
            _ => return Err(invalid()),
        }
        self.recheck_host_prefix(&job, terminal.is_some())?;
        let member = |file: &File| file.metadata()
            .map_err(|error| io_error("recheck unwritten prefix member", &self.root, error));
        let live = member(&self.current_file)?;
        let held = member(&job.append.file)?;
        if !live.is_file() || !held.is_file()
            || (live.dev(), live.ino(), live.rdev()) != (held.dev(), held.ino(), held.rdev())
        { return Err(invalid()); }
        job.append.span.verify_settled_selectors(&self.current_file, &self.root)?;
        self.verify_raw_receipt_selector()?;
        self.verify_block_device_tail_terminator_with_read(job.append.start, RawPositionedIo::SingleAttempt)?;
        Ok(UnwrittenHostPrefix(job, terminal.is_some()))
    }

    pub(crate) fn release_unwritten_host_prefix(&mut self, UnwrittenHostPrefix(mut job, was_posted): UnwrittenHostPrefix)
        -> Result<()>
    {
        self.recheck_host_prefix(&job, was_posted)?;
        // The staged counters and history never escaped this ticket.
        // Merely release the deferred hold; do not write a terminator.
        self.withdraw_hosted_append_read(&job.exclusion);
        self.prepublication_tail_verification_deferred = false;
        self.hosted_prefix_hold = None;
        job.joined = true;
        Ok(())
    }

    /// Validate the still-hidden grant without reading media or joining it.
    /// A mirror does this for both members before issuing its second barrier
    /// and again before publishing either member's index entries.
    pub(crate) fn recheck_host_prefix(&self, job: &RawHostPrefix, posted: bool) -> Result<()> {
        if !self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &job.owner))
            || !self.hosted_prefix_hold.as_ref().is_some_and(|hold| Arc::ptr_eq(hold, &job.exclusion))
            || job.exclusion.posted() != posted || !job.owner.host_selecting()
            || !job.owner.allows_mutation() || self.raw_receipt_selection != Some(job.exclusion.receipt_selection)
            || self.segment_record_digests.len() != job.held.prior_digest_count
            || self.segment_write_count != job.held.prior_write_count
            || self.enospc_bytes_written != job.held.prior_fault_bytes
            || self.prepublication_io_admitted != job.held.prior_io_admitted
            || self.prepublication_checksums_dirty
            || job.append.puts.iter().any(|put| {
                put.previous.is_some()
                    || put.history_tip.is_some()
                    || put.next.segment_id != self.current_segment_id
                    || self.raw_bodies.contains_key(put.next.key)
                    || self.receipt_bound_physical_lifetimes.contains_key(
                        &receipt_bound_physical_lifetime_id(put.next.key, put.next))
            })
        { return Err(invalid()); }
        self.recheck_host_append(&job.append, Some(job.held.first), None)
    }

    /// No provisional location enters the shared read index.
    pub(crate) fn stage_host_checkpoint(
        &mut self, start: u64, bytes: u64, first: u64,
        rows: &[(ObjectKey, &[u8], &[u8])], root: &[u8], encoded: &[u8],
    ) -> Result<RawHostCheckpoint> {
        self.stage_host_checkpoint_with_prior(start, bytes, first, rows, root, encoded, None)
    }

    pub(crate) fn stage_host_checkpoint_with_prior(
        &mut self, start: u64, bytes: u64, first: u64,
        rows: &[(ObjectKey, &[u8], &[u8])], root: &[u8], encoded: &[u8], prior_body: Option<RawPriorBody>,
    ) -> Result<RawHostCheckpoint> {
        self.stage_host_checkpoint_exact(start, bytes, first, rows, root, encoded, prior_body, None)
    }

    /// Only a new per-root lifetime row may join a hosted prepare image.
    /// Existing queue rows belong to the unchanged synchronous publisher.
    pub(crate) fn can_host_pending_root_reclaim(&self, id: ReclaimObjectKey) -> bool {
        let key = dead_object_reclaim_entry_state_key(id);
        !self.dead_object_reclaim_queue_dirty && self.dead_object_reclaim_pending_upserts.is_empty()
            && self.dead_object_reclaim_queue.entry(&id).is_none()
            && self.durable_dead_object_reclaim_queue.entry(&id).is_none()
            && self.index_location(&key).is_none() && self.version_locations(key).is_empty()
    }

    /// Arm the funded window while it is quiet, before enqueuing the row.
    pub(crate) fn fund_host_pending_root_reclaim(&mut self, start: u64, bytes: u64, first: u64) -> Result<()> {
        if self.hosted_checkpoint_offset_with_prior(bytes, None) != Some(start) || self.next_sequence != first {
            return Err(invalid());
        }
        self.begin_funded_replacement_stage(start, bytes)
    }

    pub(crate) fn stage_host_checkpoint_with_reclaim(
        &mut self, start: u64, bytes: u64, first: u64, rows: &[(ObjectKey, &[u8], &[u8])],
        root: &[u8], encoded: &[u8], entry: DeadObjectEntry,
    ) -> Result<RawHostCheckpoint> {
        self.stage_host_checkpoint_exact(start, bytes, first, rows, root, encoded, None, Some(entry))
    }

    fn stage_host_checkpoint_exact(
        &mut self, start: u64, bytes: u64, first: u64, rows: &[(ObjectKey, &[u8], &[u8])],
        root: &[u8], encoded: &[u8], prior_body: Option<RawPriorBody>, reclaim: Option<DeadObjectEntry>,
    ) -> Result<RawHostCheckpoint> {
        use crate::pool::{Pool, canonical_root_receipt_key};
        let funded = if let Some(entry) = reclaim {
            prior_body.is_none() && self.host_pending_root_reclaim_staged(entry)?
                && start.checked_add(bytes).is_some_and(|end| self.funded_prefix_end == Some(end))
                && self.current_offset == start
        } else {
            self.hosted_checkpoint_offset_with_prior(bytes, prior_body.as_ref()) == Some(start)
        };
        if !funded || self.next_sequence != first {
            return Err(invalid());
        }
        let span = self.raw_span.ok_or_else(invalid)?;
        let selection = self.raw_receipt_selection.ok_or_else(invalid)?;
        let reclaim_wire = reclaim.map(Self::encode_dead_object_reclaim_entry_state);
        let reclaim_row = reclaim.zip(reclaim_wire.as_deref())
            .map(|(entry, wire)| (dead_object_reclaim_entry_state_key(entry.object_id), wire));
        let tail = [(Pool::canonical_root_key(), root), (canonical_root_receipt_key(), encoded),
            reclaim_row.unwrap_or((Pool::canonical_root_key(), &[]))];
        let tail = &tail[..2 + usize::from(reclaim_row.is_some())];
        let n = rows.len().checked_mul(2).and_then(|n| n.checked_add(tail.len()))
            .ok_or_else(invalid)?;
        let mut keys = AppendNames::with_capacity(n);
        for &(key, _, _) in rows {
            keys.push(key);
            keys.push(crate::pool::placement_receipt_object_key(key));
        }
        for &(key, _) in tail { keys.push(key); }
        let expected = AppendRecords { pairs: rows, names: &keys, tail };
        let end = start.checked_add(bytes).and_then(|end| end.checked_add(RECORD_HEADER_LEN_U64)).ok_or_else(invalid)?;
        if !keys.unique() || expected.exact_bytes() != Some(bytes) || prior_body.as_ref().is_some_and(|prior| {
            !self.raw_prior_body_disjoint(prior, false, start..end, first, &keys)
        }) { return Err(invalid()); }
        span.verify_settled_selectors(&self.current_file, &self.root)?;
        // After binding, only this append's terminal join can release the
        // original grant. A failed stage cannot silently renew the permit.
        if prior_body.as_ref().is_some_and(|prior| !prior.bind()) { return Err(invalid()); }
        let mut attempted = false;
        let staged = self.stage_host_append(start, bytes, first, expected, Some(selection), reclaim, &mut attempted)
            .and_then(|(append, prepared)| prepared.map(|pair| (append, pair)).ok_or_else(invalid));
        if staged.is_err() && prior_body.is_some() { self.fence_raw_checkpoint_predecessor(); }
        let (append, (receipt, witness)) = staged?;
        let exclusion = Arc::new(AppendExclusion {
            span: append.span, receipt_selection: selection, generation: append.generation,
            replay: start..end, births: first..append.next, keys, has_prior_body: prior_body.is_some(),
            read_phase: APPEND_STAGED.into(),
        });
        if let Some(reader) = &self.hosted_read_file { reader.announce(&exclusion); }
        self.hosted_checkpoint_hold = Some(Arc::clone(&exclusion));
        let reclaim = reclaim.map(|entry| {
            let location = append.puts.last().map(|put| put.next)
                .filter(|location| location.key == dead_object_reclaim_entry_state_key(entry.object_id)).ok_or_else(invalid)?;
            Ok::<_, StoreError>(HostPendingReclaim { entry, location, sealed: false })
        }).transpose()?;
        Ok(RawHostCheckpoint { append, receipt, witness, exclusion, prior_body, reclaim, handoff: None })
    }

    fn stage_host_append(
        &mut self, start: u64, bytes: u64, first: u64,
        expected: AppendRecords<'_>, canonical: Option<raw_receipt_selection::Selection>, reclaim: Option<DeadObjectEntry>,
        attempted: &mut bool,
    ) -> Result<(HostAppend, Option<(ObjectLocation, raw_receipt_selection::WrittenWitness)>)> {
        self.ensure_unheld_append("stage hosted raw append")?;
        let next = first.checked_add(expected.len() as u64).ok_or_else(invalid)?;
        let end = start.checked_add(bytes).ok_or_else(invalid)?;
        let span = self.raw_span.ok_or_else(invalid)?;
        let generation = self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK;
        let file = self.current_file.try_clone().map_err(|error| io_error("retain hosted raw append member", &self.root, error))?;
        if self.host_frames.is_some() { return Err(invalid()); }
        let gather = Gather::new(start, bytes, &self.root)?;
        *attempted = true;
        if reclaim.is_none() { self.begin_funded_replacement_stage(start, bytes)?; }
        let receipt_index = canonical.map(|_| expected.len() - 1 - usize::from(reclaim.is_some()));
        self.host_frames = Some(gather);
        let staged = (|| {
            for (i, (key, payload)) in expected.iter().enumerate() {
                if receipt_index == Some(i) {
                    let birth = self.stage_raw_canonical_receipt(payload)?;
                    let suffix = reclaim.map(|entry| self.dead_object_reclaim_entry_record_bytes(entry)).transpose()?.unwrap_or(0);
                    if birth != first + i as u64 || self.current_offset.checked_add(suffix) != Some(end) {
                        return Err(invalid());
                    }
                } else if let Some(entry) = reclaim.filter(|_| i + 1 == expected.len()) {
                    let (upserts, removals) = self.prepare_dead_object_reclaim_queue_authority(None)?.ok_or_else(invalid)?;
                    if upserts.as_slice() != [entry] || !removals.is_empty() { return Err(invalid()); }
                } else {
                    self.append_host_checkpoint_object(key, payload)?;
                }
            }
            if self.current_offset != end || self.next_sequence != next
                || self.prepublication_append_start != Some(start) || self.prepublication_tail_offset(start) != Some(end)
                || end.checked_add(RECORD_HEADER_LEN_U64).is_none_or(|stop| stop > span.end.min(self.capacity_bytes()))
                || span.strict_barrier_has_work(end)
            { return Err(invalid()); }
            let image = self.host_frames.take().ok_or_else(invalid)?.seal(&self.root)?;
            let raw: &[u8] = &image;
            // Authenticate the exact sealed production frames. The
            // provider compares all these bytes, including the zero stop,
            // following the exact authorized sync.
            let checked = self.index_prepublication_batch_readback(start, raw, RecordKind::Put, false)?;
            if checked.len() != expected.len() || checked.iter().zip(expected.iter()).enumerate().any(|(i, (record, (key, payload)))| {
                record.location.key != key || record.location.sequence != first + i as u64
                    || record.raw_window_epoch != span.epoch() || record.compression_algorithm != 0
                    || raw.get(record.payload_start..record.payload_end) != Some(payload)
            }) { return Err(invalid()); }
            let prepared = if let Some((selection, idx)) = canonical.zip(receipt_index) {
                let receipt = checked[idx].location;
                let (_, encoded) = expected.at(idx);
                let parent = selection.receipt().ok_or_else(invalid)?.sequence;
                let relative = usize::try_from(receipt.record_offset.checked_sub(start).ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
                let header = raw.get(relative..relative + RECORD_HEADER_LEN).ok_or_else(invalid)?;
                let header = decode_header(header.try_into().map_err(|_| invalid())?, receipt.segment_id, receipt.record_offset)?;
                if !header.raw_receipt_prepared || header.raw_receipt_parent != Some(parent) { return Err(invalid()); }
                let birth = Self::verified_raw_receipt_birth(header, encoded)?;
                let witness = raw_receipt_selection::WrittenWitness::plan_hosted(selection, birth)?;
                Some((receipt, witness))
            } else { None };
            let visible = receipt_index.unwrap_or(expected.len());
            let domain = DomainTag::ReadVerify.derive_key();
            let puts = expected.iter().zip(&checked).enumerate().map(|(i, ((_, payload), record))| {
                let checksum = (receipt_index != Some(i)).then(|| ObjectDigest::compute(payload, &domain));
                self.staged_host_put(record.location, checksum)
            }).collect();
            Ok((HostAppend { file, span, generation, start, end, next, image, puts, visible, written: false }, prepared))
        })();
        self.funded_prefix_end = None;
        self.prepublication_append_start = None;
        self.host_frames = None;
        staged
    }

    fn append_host_checkpoint_object(&mut self, key: ObjectKey, payload: &[u8]) -> Result<()> {
        let effective = self.prepare_payload_with_fault_injection(payload)?;
        if effective.as_ref() != payload { return Err(invalid()); }
        self.put_inner(key, payload, 0, !is_strict_pool_authority_key(key), PutReplication::Ordinary, Some(checksum64(payload)))?;
        Ok(())
    }

    fn host_pending_root_reclaim_staged(&self, entry: DeadObjectEntry) -> Result<bool> {
        Ok(entry.replacement_receipt.is_none() && self.dead_object_reclaim_queue_dirty
            && self.dead_object_reclaim_pending_removals.is_empty()
            && self.dead_object_reclaim_pending_upserts.len() == 1
            && self.dead_object_reclaim_pending_upserts.get(&entry.object_id) == Some(&entry)
            && self.dead_object_reclaim_pending_upsert_record_bytes == self.dead_object_reclaim_entry_record_bytes(entry)?
            && self.dead_object_reclaim_queue.entry(&entry.object_id) == Some(entry)
            && self.durable_dead_object_reclaim_queue.entry(&entry.object_id).is_none())
    }

    fn recheck_host_append(&self, job: &HostAppend, held_first: Option<u64>, reclaim: Option<&HostPendingReclaim>) -> Result<()> {
        let same_span = self.raw_span.is_some_and(|span| {
            host_span_matches(span, job.span) && !span.strict_barrier_has_work(job.end)
        });
        if self.raw_span_transition_uncertain || !self.prepublication_tail_verification_deferred
            || self.funded_prefix_end.is_some() || self.prepublication_append_start.is_some()
            || !self.prepublication_append_bytes.is_empty() || !same_span
            || (self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK) != job.generation
            || (self.current_offset, self.next_sequence) != held_first.map_or((job.end, job.next), |first| (job.start, first))
            || self.reclaim_receipts_dirty
            || self.snapshot_extent_pin_set_dirty || !self.dead_object_reclaim_pending_removals.is_empty()
            || self.space_book.dirty_count() != 0
            || match reclaim {
                Some(reclaim) if !reclaim.sealed => !self.host_pending_root_reclaim_staged(reclaim.entry)?,
                _ => self.dead_object_reclaim_queue_dirty || self.dead_object_reclaim_pending_upsert_record_bytes != 0,
            }
            || reclaim.is_some_and(|row| row.sealed != job.written
                || (row.sealed && (self.dead_object_reclaim_queue.entry(&row.entry.object_id) != Some(row.entry)
                    || self.durable_dead_object_reclaim_queue.entry(&row.entry.object_id) != Some(row.entry))))
            || job.puts.iter().any(|put| {
                let queue_visible = job.written && reclaim.is_some_and(|row| row.location == put.next);
                !self.host_put_current(put, job.written, queue_visible)
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn recheck_host_checkpoint(&self, job: &RawHostCheckpoint, posted: bool) -> Result<()> {
        self.check_host_checkpoint_hold(job, posted)?;
        job.append.span.verify_settled_selectors(&self.current_file, &self.root)
    }

    pub(crate) fn check_host_checkpoint_hold(&self, job: &RawHostCheckpoint, posted: bool) -> Result<()> {
        self.recheck_host_append(&job.append, None, job.reclaim.as_ref())?;
        if !self.hosted_checkpoint_hold.as_ref().is_some_and(|hold| Arc::ptr_eq(hold, &job.exclusion))
            || job.exclusion.posted() != posted
            || !self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| gate.allows_mutation() && gate.host_selecting())
            || !self.raw_receipt_selection.is_some_and(|choice| job.witness.hosted_matches(choice))
            || !self.host_checkpoint_prior_body_current(job)
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn host_checkpoint_prior_body_current(&self, job: &RawHostCheckpoint) -> bool {
        job.prior_body.as_ref().is_none_or(|prior| {
            self.hosted_prior_exclusion().is_some_and(|hold| std::ptr::eq(hold, job.exclusion.as_ref()))
                && self.raw_prior_body_disjoint(prior, true, job.exclusion.replay.clone(),
                    job.exclusion.births.start, &job.exclusion.keys)
        })
    }

    /// Only after the original prepare Done has verified the full image.
    /// Use the ordinary durable-queue join and reread the exact local row.
    pub(crate) fn finish_host_checkpoint_prepare(&mut self, job: &mut RawHostCheckpoint) -> Result<()> {
        self.join_written_host_append(&mut job.append)?;
        if let Some(reclaim) = &mut job.reclaim {
            if reclaim.sealed || !self.host_pending_root_reclaim_staged(reclaim.entry)? { return Err(invalid()); }
            let put = job.append.puts.last().filter(|put| put.next == reclaim.location).ok_or_else(invalid)?;
            self.select_host_put(put);
            self.finish_dead_object_reclaim_queue_authority(&[reclaim.entry], &[])?;
            reclaim.sealed = true;
        }
        Ok(())
    }

    fn staged_host_put(&self, next: ObjectLocation, checksum: Option<ObjectDigest>) -> StagedPut {
        StagedPut { previous: self.index_location(&next.key), history_tip: self.history.read().unwrap()
            .get(&next.key).and_then(|rows| rows.last()).copied(), next, checksum }
    }

    fn host_put_current(&self, put: &StagedPut, written: bool, selected: bool) -> bool {
        let visible = if selected { Some(put.next) } else { put.previous };
        let history = if written { Some(put.next) } else { put.history_tip };
        self.index_location(&put.next.key) == visible
            && self.history.read().unwrap().get(&put.next.key).and_then(|rows| rows.last()).copied()
                == history
    }

    fn join_written_host_put(&mut self, put: &StagedPut) -> Result<()> {
        self.record_written_store_put(put.next, ReceiptBoundPhysicalLifetime::from_location(put.next.key, put.next))
    }

    fn join_written_host_append(&mut self, job: &mut HostAppend) -> Result<()> {
        if job.written || job.puts.iter().any(|put| !self.host_put_current(put, false, false)) { return Err(invalid()); }
        for put in &job.puts { self.join_written_host_put(put)?; }
        job.written = true;
        Ok(())
    }

    fn select_host_put(&mut self, put: &StagedPut) {
        self.account_store_put(put.next, !is_strict_pool_authority_key(put.next.key), false);
        self.set_index_location(put.next.key, put.next);
        if let Some(checksum) = put.checksum { self.checksums.insert(put.next.key, checksum); }
    }

    fn publish_host_append(&mut self, job: &HostAppend) {
        for put in &job.puts[..job.visible] { self.select_host_put(put); }
        self.prepublication_tail_verification_deferred = false;
        self.prepublication_checksums_dirty = false;
    }

    fn host_handoff_only_queue(&self) -> bool {
        self.raw_prefix_quiet_except_queue(self.next_sequence)
            && self.commit_group.current_is_empty() && !self.intent_log_tx_open
            && self.replicas.is_empty() && self.options.replica_count() == 0
            && self.prepared_receipt_activation.is_none() && self.funded_prefix_end.is_none()
            && self.raw_selectors_need_no_barrier_work()
    }

    pub(crate) fn stage_host_checkpoint_handoff(&mut self, job: &mut RawHostCheckpoint,
        replacement: DeadObjectReplacementReceipt,
    ) -> Result<()> {
        self.ensure_unheld_append("stage hosted mirror handoff")?;
        let pending = job.reclaim.as_ref().filter(|row| row.sealed).ok_or_else(invalid)?;
        let id = pending.entry.object_id;
        let generation = replacement.receipt_generation;
        let entry = pending.entry.with_replacement_receipt(replacement);
        let start = job.append.end;
        let bytes = self.dead_object_reclaim_entry_record_bytes(entry)?;
        let end = start.checked_add(bytes).ok_or_else(invalid)?;
        let stop_end = end.checked_add(RECORD_HEADER_LEN_U64).ok_or_else(invalid)?;
        let next = job.append.next.checked_add(1).ok_or_else(invalid)?;
        let span = self.raw_span.filter(|span| host_span_matches(*span, job.append.span)).ok_or_else(invalid)?;
        let selection = self.raw_receipt_selection.filter(|selection| selection.receipt().is_some_and(|birth| birth.sequence == job.birth()))
            .ok_or_else(invalid)?;
        if job.handoff.is_some() || !self.host_handoff_only_queue() || !self.has_synchronous_record_appends()
            || self.current_offset != start || self.next_sequence != job.append.next
            || self.pending_filesystem_intent_repair_dataset().is_some()
            || (self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK) != job.append.generation
            || self.index_location(&pending.location.key) != Some(pending.location)
            || self.durable_dead_object_reclaim_queue.entry(&id) != Some(pending.entry)
            || self.dead_object_reclaim_queue.entry(&id) != Some(entry)
            || !self.dead_object_reclaim_queue_dirty || self.dead_object_reclaim_pending_upserts.len() != 1
            || self.dead_object_reclaim_pending_upserts.get(&id) != Some(&entry)
            || !self.dead_object_reclaim_pending_removals.is_empty()
            || self.dead_object_reclaim_pending_upsert_record_bytes != bytes
            || pending.entry.death_commit_group != generation || pending.entry.enqueued_at_txg != generation
            || !self.fits_raw_checkpoint_prefix(bytes) || !span.stays_in_append_span(end)
        { return Err(invalid()); }
        self.verify_raw_receipt_selector()?;
        span.verify_settled_selectors(&self.current_file, &self.root)?;
        let relative = usize::try_from(pending.location.record_offset.checked_sub(job.append.start).ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let stop = job.append.image.len().checked_sub(RECORD_HEADER_LEN).ok_or_else(invalid)?;
        let prior = job.append.image.get(relative..stop).ok_or_else(invalid)?;
        let span_bytes = span.selector().encode(span.identity());
        let barrier = Barrier::full_handoff(raw_receipt_wire::OFFSETS, &selection.hosted_predecessor(),
            (pending.location.record_offset, prior), start, &[(raw_span::SELECTOR, &span_bytes),
                (raw_span::SELECTOR + raw_span::ALIGN, &span_bytes)])
            .map_err(|error| io_error("seal protected mirror full handoff", &self.root, error))?;

        // Same emitter and pending-row comparison as the serial final
        // handoff. Its only output here is a private sealed frame; no member
        // sync or use of the newly staged index is allowed before Done.
        let gather = Gather::new(start, bytes, &self.root)?;
        self.begin_prepublication_append_batch();
        self.funded_prefix_end = Some(end);
        self.host_frames = Some(gather);
        let staged = (|| {
            let (upserts, removals) = self.prepare_dead_object_reclaim_queue_authority(Some((id, generation)))?.ok_or_else(invalid)?;
            if upserts.as_slice() != [entry] || !removals.is_empty() || self.next_sequence != next
                || self.current_offset != end || self.prepublication_tail_offset(start) != Some(end)
            { return Err(invalid()); }
            let image = self.host_frames.take().ok_or_else(invalid)?.seal(&self.root)?;
            let checked = self.index_prepublication_batch_readback(start, &image, RecordKind::Put, false)?;
            let [record] = checked.as_slice() else { return Err(invalid()); };
            let location = record.location;
            let payload = Self::encode_dead_object_reclaim_entry_state(entry);
            if location.key != pending.location.key || location.sequence != job.append.next
                || record.raw_window_epoch != span.epoch() || record.compression_algorithm != 0
                || image.get(record.payload_start..record.payload_end) != Some(payload.as_slice())
            { return Err(invalid()); }
            let checksum = ObjectDigest::compute(&payload, &DomainTag::ReadVerify.derive_key());
            let put = self.staged_host_put(location, Some(checksum));
            let mut keys = AppendNames::with_capacity(1);
            keys.push(location.key);
            let exclusion = Arc::new(AppendExclusion {
                span, receipt_selection: selection, generation: job.append.generation,
                replay: start..stop_end, births: job.append.next..next, keys, has_prior_body: false,
                // This hold is not a disjoint-placement offer.
                read_phase: APPEND_STAGED.into(),
            });
            Ok(HostFinalReclaim { entry, put, selection, exclusion, image, barrier: Some(barrier), joined: false })
        })();
        self.funded_prefix_end = None;
        self.prepublication_append_start = None;
        self.host_frames = None;
        let staged = staged?;
        self.hosted_checkpoint_hold = Some(Arc::clone(&staged.exclusion));
        job.handoff = Some(staged);
        Ok(())
    }

    pub(crate) fn recheck_host_checkpoint_handoff(&self, job: &RawHostCheckpoint, posted: bool, joined: bool) -> Result<()> {
        let pending = job.reclaim.as_ref().filter(|row| row.sealed).ok_or_else(invalid)?;
        let final_row = job.handoff.as_ref().ok_or_else(invalid)?;
        let location = final_row.put.next;
        let end = location.record_offset.checked_add(Self::checked_record_total_len_u64(location.payload_len)).ok_or_else(invalid)?;
        let span = self.raw_span.filter(|span| host_span_matches(*span, job.append.span)).ok_or_else(invalid)?;
        let durable = if joined { final_row.entry } else { pending.entry };
        let held = if joined { self.hosted_checkpoint_hold.is_none() } else {
            self.hosted_checkpoint_hold.as_ref().is_some_and(|hold| Arc::ptr_eq(hold, &final_row.exclusion))
        };
        if !held || final_row.joined != joined || final_row.barrier.is_none() != posted
            || self.prepublication_tail_verification_deferred == joined || self.current_offset != end
            || location.sequence.checked_add(1) != Some(self.next_sequence) || span.strict_barrier_has_work(end)
            || (self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK) != job.append.generation
            || self.raw_receipt_selection != Some(final_row.selection) || self.index_location(&job.receipt.key) != Some(job.receipt)
            || self.funded_prefix_end.is_some() || self.prepublication_append_start.is_some()
            || self.host_frames.is_some() || !self.prepublication_append_bytes.is_empty()
            || self.reclaim_receipts_dirty || self.snapshot_extent_pin_set_dirty
            || self.durable_dead_object_reclaim_queue.entry(&pending.entry.object_id) != Some(durable)
            || self.dead_object_reclaim_queue.entry(&pending.entry.object_id) != Some(final_row.entry)
            || !self.host_put_current(&final_row.put, joined, joined)
            || self.dead_object_reclaim_queue_dirty == joined || !self.dead_object_reclaim_pending_removals.is_empty()
            || (!joined && (self.dead_object_reclaim_pending_upserts.len() != 1
                || self.dead_object_reclaim_pending_upserts.get(&pending.entry.object_id) != Some(&final_row.entry)
                || self.dead_object_reclaim_pending_upsert_record_bytes != Self::checked_record_total_len_u64(location.payload_len)))
            || (joined && (!self.host_handoff_only_queue() || !self.dead_object_reclaim_pending_upserts.is_empty()
                || self.dead_object_reclaim_pending_upsert_record_bytes != 0))
        { return Err(invalid()); }
        self.verify_raw_receipt_selector()?;
        span.verify_settled_selectors(&self.current_file, &self.root)?;
        if joined { self.verify_dead_object_reclaim_entry_state_local(final_row.entry)?; }
        Ok(())
    }

    pub(crate) fn finish_host_checkpoint_handoff(&mut self, job: &mut RawHostCheckpoint) -> Result<()> {
        self.recheck_host_checkpoint_handoff(job, true, false)?;
        let final_row = job.handoff.as_mut().ok_or_else(invalid)?;
        self.join_written_host_put(&final_row.put)?;
        self.select_host_put(&final_row.put);
        self.finish_dead_object_reclaim_queue_authority(&[final_row.entry], &[])?;
        self.prepublication_tail_verification_deferred = false;
        self.prepublication_checksums_dirty = false;
        if !self.host_handoff_only_queue() || self.dead_object_reclaim_queue_dirty { return Err(invalid()); }
        final_row.joined = true;
        self.hosted_checkpoint_hold = None;
        Ok(())
    }

    /// The Pool drove the exact two phases. No read, write or repair can be
    /// substituted here for the original host selection completion.
    pub(crate) fn finish_host_checkpoint(&mut self, job: &RawHostCheckpoint) -> Result<()> {
        if !self.hosted_checkpoint_hold.as_ref().is_some_and(|hold| Arc::ptr_eq(hold, &job.exclusion))
            || !self.host_checkpoint_prior_body_current(job)
            || !job.append.written
            || job.reclaim.as_ref().is_some_and(|row| !row.sealed)
        {
            return Err(invalid());
        }
        self.withdraw_hosted_append_read(&job.exclusion);
        job.witness.accept_hosted(self.raw_receipt_selection.as_mut().ok_or_else(invalid)?)?;
        self.publish_host_append(&job.append);
        self.set_index_location(job.receipt.key, job.receipt);
        if job.prior_body.as_ref().is_some_and(|prior| !prior.join()) {
            self.fence_raw_checkpoint_predecessor();
            return Err(invalid());
        }
        self.hosted_checkpoint_hold = None;
        Ok(())
    }

    fn withdraw_hosted_append_read(&self, hold: &Arc<AppendExclusion>) {
        hold.withdraw_read();
        if let Some(reader) = &self.hosted_read_file { reader.withdraw(hold); }
    }
}

fn host_span_matches(current: raw_span::Active, held: raw_span::Active) -> bool {
    current.selector() == held.selector() && current.identity() == held.identity()
        && current.epoch() == held.epoch() && current.start == held.start && current.end == held.end
        && current.held_workspace() == held.held_workspace() && !current.needs_repair()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_member_observes_draft_join_and_the_exact_parked_cut() {
        use super::super::block_device_open_tests::{block_options, block_test_identity};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member.img");
        File::create(&path).unwrap().set_len(64 << 20).unwrap();
        let id = block_test_identity();
        LocalObjectStore::initialize_block_device_bootstrap(&path, id).unwrap();
        let mut store = LocalObjectStore::open_block_device_writable_existing(&path, block_options(16 << 20), id).unwrap();
        let gate = Arc::new(RawMutationGate::new(true));
        store.install_pool_raw_mutation_guard(Arc::clone(&gate));
        let cached = store.raw_read_source().unwrap().unwrap();
        let key = ObjectKey::from_name(b"member-cut body");
        let copy = crate::pool::placement_receipt_object_key(key);
        store.begin_prepublication_append_batch();
        for (key, payload) in [(key, b"body".as_slice()), (copy, b"receipt".as_slice())] {
            store.put_prepublication_pool_internal_with_checksum(key, payload, checksum64(payload)).unwrap();
        }
        assert!(store.location_of(copy).is_some());
        assert!(!store.hosted_read_slots_available());
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Pending));
        store.finish_prepublication_append_batch().unwrap();
        assert!(store.hosted_read_slots_available());
        let pair = (store.location_of(key).unwrap(), store.location_of(copy).unwrap());
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Current(found) if found == pair));
        let hold = Arc::new(AppendExclusion {
            span: store.raw_span.unwrap(), receipt_selection: store.raw_receipt_selection.unwrap(),
            generation: cached.expected, replay: store.current_offset..store.current_offset + RECORD_HEADER_LEN_U64,
            births: store.next_sequence..store.next_sequence + 1, keys: AppendNames::with_capacity(0),
            has_prior_body: false, read_phase: APPEND_STAGED.into(),
        });
        store.hosted_read_file.as_ref().unwrap().announce(&hold);
        assert!(gate.begin_host_selection());
        // An announcement is not sufficient. Only a posted first leg
        // covers the exact mate, never a draft, send or withdrawn hold.
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Pending));
        let first = AppendExclusion {
            span: hold.span, receipt_selection: hold.receipt_selection, generation: hold.generation,
            replay: hold.replay.clone(), births: hold.births.clone(), keys: AppendNames::with_capacity(0),
            has_prior_body: false, read_phase: APPEND_STAGED.into(),
        };
        assert!(hold.reserve_peer(&first).is_err());
        assert!(first.start_send());
        assert!(hold.reserve_peer(&first).is_err());
        first.confirm_send();
        hold.reserve_peer(&first).unwrap();
        assert!(!hold.posted());
        assert!(!hold.readable_at(cached.expected.wrapping_add(1)));
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Current(found) if found == pair));
        store.retired_raw_births.write().unwrap().insert(pair.1.sequence);
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Excluded));
        store.retired_raw_births.write().unwrap().remove(&pair.1.sequence);
        assert!(hold.start_send());
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Pending));
        hold.confirm_send();
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Current(found) if found == pair));
        store.retired_raw_births.write().unwrap().insert(pair.0.sequence);
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Excluded));
        store.retired_raw_births.write().unwrap().remove(&pair.0.sequence);
        store.withdraw_hosted_append_read(&hold);
        assert!(!hold.readable_at(cached.expected));
        assert!(hold.reserve_peer(&first).is_err());
        assert!(!hold.start_send());
        assert!(!store.hosted_read_slots_available());
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Pending));
        gate.finish_host_selection();
        assert!(store.hosted_read_slots_available());
        assert!(matches!(cached.hosted_pair(key, copy).unwrap(), HostedPair::Current(found) if found == pair));
    }

    #[test]
    fn prefix_names_keep_wire_order_and_detect_aliases_after_spill() {
        let a = ObjectKey::from_name(b"file a");
        let b = ObjectKey::from_name(b"file b");
        let tail = ObjectKey::from_name(b"selected tail");
        let receipt = crate::pool::placement_receipt_object_key;
        let rows: [FilePair<'_>; 2] = [(a, b"A", b"receipt A"), (b, b"BB", b"receipt B")];
        let trailing: [AppendRecord<'_>; 1] = [(tail, b"tail")];
        let mut keys = AppendNames::with_capacity(INLINE_APPEND_NAMES);
        for key in [a, receipt(a), b, receipt(b), tail] { keys.push(key); }
        assert!(matches!(&keys, AppendNames::Inline { .. }));
        assert!(keys.unique() && keys.contains(&tail));
        let expected = AppendRecords { pairs: &rows, names: &keys, tail: &trailing };
        let exact: [AppendRecord<'_>; 5] = [(a, b"A"), (receipt(a), b"receipt A"),
            (b, b"BB"), (receipt(b), b"receipt B"), (tail, b"tail")];
        assert_eq!(expected.iter().collect::<Vec<_>>(), exact);
        assert_eq!(expected.exact_bytes(), Some(exact.iter().map(|(_, payload)| {
            LocalObjectStore::checked_record_total_len_u64(payload.len() as u64)
        }).sum()));
        keys.push(ObjectKey::from_name(b"spill boundary"));
        keys.push(a);
        assert!(matches!(&keys, AppendNames::Heap(_)));
        assert!(!keys.unique(), "spill must preserve and detect every exact name");
    }
}
