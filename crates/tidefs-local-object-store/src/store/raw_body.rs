// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Detached member writes. The worker holds a range, not a publication grant.

use super::*;
#[cfg(target_os = "linux")]
use std::io::IoSlice;
use std::ops::Range;
use std::sync::Weak;

// Reserve sequence numbers in batches. The selected inventory makes the
// entire tranche unavailable to ordinary replay and burns the unused tail
// on reopen. Placement receipt generations are a different number space.
#[cfg(target_os = "linux")]
const BIRTH_TRANCHE: u64 = (raw_span_wire::MAX_DELTAS * raw_span_wire::MAX_DELTA_ROWS) as u64;
#[cfg(target_os = "linux")]
const MAX_HELD: usize = 16;
#[cfg(target_os = "linux")]
const LOW_SLOTS: usize = 4;
#[cfg(target_os = "linux")]
const ROTATION_SLOTS: usize = 8;

#[derive(Debug, Default)]
pub(super) struct Bodies {
    #[cfg(target_os = "linux")]
    births: Range<u64>,
    #[cfg(target_os = "linux")]
    enabled: bool,
    held: Vec<Held>,
    // Outside the complete append window and all selected metadata/records.
    // Only a base checkpoint changes this geometry; deltas debit it in place.
    #[cfg(target_os = "linux")]
    gap_epoch: u64,
    #[cfg(target_os = "linux")]
    gaps: Gaps,
    #[cfg(target_os = "linux")]
    tight_runway: bool,
    #[cfg(target_os = "linux")]
    refused: Option<RunwayQuote>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RunwayQuote {
    span: raw_span_wire::Selector,
    stop: u64,
    bytes: u64,
    floor: u64,
}

#[cfg(target_os = "linux")]
struct RefillGeometry {
    descriptor: u64,
    window: Range<u64>,
    runway: Range<u64>,
    inventory_bytes: usize,
}

#[cfg(target_os = "linux")]
fn runway_bytes(spare: u64, grant: u64, share_append: bool) -> Option<u64> {
    let mut bytes = spare.min(raw_span_wire::MAX_DELTA_RECOVERY_BYTES);
    // Detached space cannot also admit the next file. Keep an append
    // peer whenever two grants fit. With less, preserve the one-grant
    // minimum, so a failed quote still has exactly the same retry key.
    if share_append { bytes = bytes.min(grant.max(spare / 2)); }
    let aligned = bytes / raw_span::ALIGN * raw_span::ALIGN;
    (aligned >= grant).then_some(aligned)
}

#[cfg(target_os = "linux")]
impl RunwayQuote {
    fn plan(self, active: raw_span::Active, limit: u64, history: &StoreHistory,
        held: impl Iterator<Item = Range<u64>>, share_append: bool,
    ) -> Result<Option<RefillGeometry>> {
        // Both admission paths require a settled singleton and no mirror
        // omissions. Price before collecting ranges, so an inventory over
        // the recovery limit cannot first allocate an unbounded sort.
        let layout = raw_inventory::Layout::for_member(limit);
        let Some(inventory_bytes) = layout.encoded_len(history, &RawMirrorOmissions::new()) else { return Ok(None); };
        let mut occupied = LocalObjectStore::inventory_ranges(history, limit)?;
        occupied.extend(held);
        let Some((descriptor, mut window)) = active.plan_retaining_checkpoint(
            self.stop, limit, inventory_bytes as u64, occupied,
        )? else { return Ok(None); };
        let capacity = limit.saturating_sub(raw_span::DATA_START);
        let free = data_append_credit(capacity, window.end.saturating_sub(window.start).saturating_sub(RECORD_HEADER_LEN_U64));
        let Some(bytes) = runway_bytes(free.saturating_sub(self.floor), self.bytes, share_append) else {
            return Ok(None);
        };
        let end = window.end;
        window.end -= bytes;
        Ok(Some(RefillGeometry { descriptor, runway: window.end..end, window, inventory_bytes }))
    }
}

#[cfg(target_os = "linux")]
enum RefillState {
    Reserved,
    Started,
    Refused,
    Activated(raw_span::Active, Range<u64>),
}

/// The management thread borrows the existing import, not a second Store.
/// Map references are frozen by the same gate as the live writer.
#[cfg(target_os = "linux")]
pub(crate) struct RawBodyRefill {
    owner: Arc<RawMutationGate>,
    file: File,
    path: PathBuf,
    active: raw_span::Active,
    receipt: raw_receipt_selection::Selection,
    limit: u64,
    segment: u64,
    frontier: (u64, u64),
    recovered_header: Option<[u8; RECORD_HEADER_LEN]>,
    next_birth: u64,
    quote: RunwayQuote,
    pub(crate) share_append: bool,
    state: RefillState,
    index: Arc<RwLock<StoreIndex>>,
    history: Arc<RwLock<StoreHistory>>,
    retired: Arc<RwLock<BTreeSet<u64>>>,
    generation: Arc<AtomicU64>,
    expected_generation: u64,
    joined: bool,
}

#[cfg(target_os = "linux")]
impl RawBodyRefill {
    fn current(&self) -> bool {
        self.owner.owns(PhysicalDuty::Retain)
            && self.generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK == self.expected_generation
    }

    pub(crate) fn run(&mut self, turn: &crate::host_io::CheckpointTurn) -> Result<()> {
        let result = self.activate(turn);
        if result.is_err() { self.owner.fence_transition(); }
        result
    }

    fn activate(&mut self, turn: &crate::host_io::CheckpointTurn) -> Result<()> {
        let revoked = || !turn.permits_follower() || turn.publication_host().is_none();
        if !matches!(self.state, RefillState::Reserved) || revoked() || !self.current() {
            return Err(invalid("retaining refill lost its original custody"));
        }
        self.state = RefillState::Started;
        // Only the frozen management caller walks the retained records.
        // No body range can remain outstanding at reservation. Insufficient
        // space is a non-writing result, distinct from a failed transition.
        let Some(geometry) = self.quote.plan(self.active, self.limit,
            &self.history.read().unwrap(), std::iter::empty(), self.share_append)? else {
            self.state = RefillState::Refused;
            return Ok(());
        };
        if revoked() || !self.current() { return Err(invalid("retaining refill lost the frozen plan")); }
        let once = RawPositionedIo::SingleAttempt;
        let file = &self.file;
        let path = &self.path;
        let omissions = RawMirrorOmissions::new();
        let intent = RawIntentShadow::new();
        once.sync_data(file).map_err(|error| io_error("sync detached raw checkpoint predecessor", path, error))?;
        let interrupted = Self::check_recovered_header(file, path, self.frontier.0, self.recovered_header)?;
        let replay_limit = if interrupted || self.active.has_empty_checkpoint(self.frontier.0) {
            self.limit
        } else {
            Self::verify_stop(file, path, self.frontier.0)?;
            self.frontier.0
        };
        let payload = {
            let index = self.index.read().unwrap();
            let history = self.history.read().unwrap();
            let retired = self.retired.read().unwrap();
            LocalObjectStore::verify_raw_checkpoint_image(file, path, self.limit, self.active,
                replay_limit, self.frontier, self.receipt, &index, &history, &retired, &omissions, &intent, true)?;
            raw_inventory::encode(raw_inventory::Layout::for_member(self.limit), &index, &history,
                &retired, self.next_birth, &omissions)?.filter(|payload| payload.len() == geometry.inventory_bytes)
                .ok_or_else(|| invalid("retaining refill inventory changed after quoting its encoded size"))?
        };
        let transition = self.active.checkpoint_transition(geometry.descriptor, geometry.window, payload, self.limit)?;
        if revoked() || !self.current() { return Err(invalid("retaining refill lost its predecessor before staging")); }
        transition.stage(file, path, once)?;
        once.sync_data(file).map_err(|error| io_error("refill detached raw inventory", path, error))?;
        self.receipt.verify_checkpoint_predecessor(file, path)?;
        // A crash after the first selector exposes this exact header to
        // both userspace and native replay. Reject an apparent successor
        // record *before* selecting; the old window may still need those
        // bytes, so clearing them early is not an alternative.
        let mut observed = [0; RECORD_HEADER_LEN];
        once.read_at(file, &mut observed, transition.next.start)
            .map_err(|error| io_error("observe retaining refill stop", path, error))?;
        if crate::record_wire::observed_window_epoch(&observed) == transition.next.epoch() {
            return Err(invalid("retaining refill found a preexisting successor record"));
        }
        // Sample after the complete inventory readback. Once we issue the
        // first choice, the original owner still owes the mate and stop;
        // the live join will refuse a revoked ticket.
        let next = transition.publish_checked(file, path, once, || {
            if revoked() || !self.current() { return Err(invalid("retaining refill lost its selector turn")); }
            Ok(())
        })?;
        if observed != [0; RECORD_HEADER_LEN] {
            once.write_at(file, &[0; RECORD_HEADER_LEN], next.start)
                .map_err(|error| io_error("initialize retaining refill stop", path, error))?;
            once.sync_data(file).map_err(|error| io_error("sync retaining refill stop", path, error))?;
        }
        next.verify_settled_selectors(file, path)?;
        self.receipt.verify_checkpoint_predecessor(file, path)?;
        Self::verify_stop(file, path, next.start)?;
        self.state = RefillState::Activated(next, geometry.runway);
        Ok(())
    }

    fn check_recovered_header(file: &File, path: &Path, at: u64,
        recovered: Option<[u8; RECORD_HEADER_LEN]>) -> Result<bool>
    {
        let Some(expected) = recovered else { return Ok(false); };
        let mut observed = [0; RECORD_HEADER_LEN];
        RawPositionedIo::SingleAttempt.read_at(file, &mut observed, at)
            .map_err(|error| io_error("verify interrupted append before retaining refill", path, error))?;
        if observed != expected { return Err(invalid("interrupted append header changed since import")); }
        // Header equality alone grants nothing. The caller must scan past
        // this offset to reject a subsequently completed or extended frame.
        Ok(true)
    }

    fn verify_stop(file: &File, path: &Path, at: u64) -> Result<()> {
        let mut bytes = [0xff; RECORD_HEADER_LEN];
        RawPositionedIo::SingleAttempt.read_at(file, &mut bytes, at)
            .map_err(|error| io_error("verify retaining refill stop", path, error))?;
        if bytes != [0; RECORD_HEADER_LEN] { return Err(invalid(RAW_TAIL_TERMINATOR_CHANGED)); }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for RawBodyRefill {
    fn drop(&mut self) {
        if !self.joined { self.owner.fence_transition(); }
    }
}

#[derive(Debug)]
struct Held {
    range: Range<u64>,
    hold: Weak<Hold>,
    #[cfg(target_os = "linux")]
    selected: bool,
}

struct Hold {
    range: Range<u64>,
    keys: Vec<ObjectKey>,
    #[cfg(target_os = "linux")]
    births: Range<u64>,
    #[cfg(target_os = "linux")]
    phase: AtomicU8,
}

#[cfg(target_os = "linux")]
const BODY_WRITE: u8 = 0;
#[cfg(target_os = "linux")]
const BODY_BOUND: u8 = 1;
#[cfg(target_os = "linux")]
const BODY_AFTER_APPEND: u8 = 2;
#[cfg(target_os = "linux")]
const BODY_SELECTING: u8 = 3;

/// A candidate identity only. It retains neither the grant nor its file.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub(crate) struct RawBodyKey(Weak<Hold>);

#[cfg(target_os = "linux")]
impl RawBodyKey {
    pub(crate) fn same(&self, other: &Self) -> bool { Weak::ptr_eq(&self.0, &other.0) }
}

/// A pre-selector reservation in this exact Store. A weak reference does
/// not keep a dropped body grant alive or make it available to a retry.
#[cfg(target_os = "linux")]
pub(crate) struct RawPriorBody {
    hold: Weak<Hold>,
    span: raw_span_wire::Selector,
    receipt: raw_receipt_selection::Selection,
    generation: u64,
    frontier: (u64, u64),
    ceiling: u64,
}

#[cfg(target_os = "linux")]
impl RawPriorBody {
    fn advance(&self, from: u8, to: u8) -> bool {
        self.hold.upgrade().is_some_and(|hold| {
            hold.phase.compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire).is_ok()
        })
    }

    pub(super) fn bind(&self) -> bool { self.advance(BODY_WRITE, BODY_BOUND) }
    pub(super) fn join(&self) -> bool { self.advance(BODY_BOUND, BODY_AFTER_APPEND) }

    pub(super) fn bound(&self) -> bool {
        self.hold.upgrade().is_some_and(|hold| hold.phase.load(Ordering::Acquire) == BODY_BOUND)
    }
}

impl Bodies {
    pub(super) fn contains_key(&self, key: ObjectKey) -> bool {
        self.held.iter().any(|entry| entry.hold.upgrade().is_some_and(|hold| hold.keys.contains(&key)))
    }

    #[cfg(target_os = "linux")]
    fn unselected(&self) -> (usize, u64) {
        self.held.iter().filter(|entry| !entry.selected && entry.hold.strong_count() != 0)
            .fold((0, 0), |(n, bytes), entry| (n + 1, bytes + entry.range.end - entry.range.start))
    }

    #[cfg(target_os = "linux")]
    fn free_births(&self) -> u64 {
        self.births.end - self.births.start
    }

    pub(super) fn ranges(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        self.held.iter().filter(|entry| entry.hold.strong_count() != 0).map(|entry| entry.range.clone())
    }

    #[cfg(target_os = "linux")]
    fn owns(&self, hold: &Arc<Hold>) -> bool {
        self.held.iter().any(|entry| entry.hold.as_ptr() == Arc::as_ptr(hold))
    }

    #[cfg(target_os = "linux")]
    fn reap(&mut self) {
        let gaps = &mut self.gaps;
        self.held.retain(|entry| {
            if entry.hold.strong_count() != 0 {
                return true;
            }
            if !entry.selected {
                gaps.release(entry.range.clone());
            }
            false
        });
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
struct Gaps {
    by_start: BTreeMap<u64, u64>,
    by_size: BTreeSet<(u64, u64)>,
}

#[cfg(target_os = "linux")]
impl Gaps {
    fn find(&self, bytes: u64) -> Option<Range<u64>> {
        let &(_, start) = self.by_size.range((bytes, 0)..).next()?;
        Some(start..start + bytes)
    }

    fn insert(&mut self, range: Range<u64>) {
        self.by_size.insert((range.end - range.start, range.start));
        self.by_start.insert(range.start, range.end);
    }

    fn remove(&mut self, start: u64) -> Option<u64> {
        let end = self.by_start.remove(&start)?;
        self.by_size.remove(&(end - start, start));
        Some(end)
    }

    fn take(&mut self, range: &Range<u64>) {
        let end = self.remove(range.start).expect("exact free range");
        if range.end < end {
            self.insert(range.end..end);
        }
    }

    fn release(&mut self, mut range: Range<u64>) {
        if let Some((&before, &end)) = self.by_start.range(..range.start).next_back() {
            if end == range.start {
                let _ = self.remove(before);
                range.start = before;
            }
        }
        if let Some(end) = self.remove(range.end) {
            range.end = end;
        }
        self.insert(range);
    }
}

/// The complete grant: body, receipt and private selector workspace. The
/// metadata slot is charged before the provider may touch either frame.
#[cfg(target_os = "linux")]
#[must_use]
pub(crate) struct RawBodyBatch {
    hold: Arc<Hold>,
    file: File,
    frames: Vec<BodyFrame>,
    metadata: u64,
}

#[cfg(target_os = "linux")]
struct BodyFrame {
    install: InventoryInstall,
    checksum: ObjectDigest,
    header: [u8; RECORD_HEADER_LEN],
    footer: [u8; RECORD_FOOTER_LEN],
    trailer: [u8; INTEGRITY_TRAILER_V2_LEN],
}

#[cfg(target_os = "linux")]
impl BodyFrame {
    fn new(key: ObjectKey, sequence: u64, offset: u64, payload: &[u8]) -> Self {
        let record = RecordHeader {
            format_version: RECORD_FORMAT_VERSION,
            raw_window_epoch: 0,
            raw_receipt_parent: None,
            raw_receipt_prepared: false,
            kind: RecordKind::Put,
            sequence, key,
            payload_len: payload.len() as u64,
            payload_checksum: checksum64(payload),
            compression_algorithm: 0,
        };
        let frame = encode_record_frame(record, payload);
        let destination = ObjectLocation {
            key, segment_id: 0, record_offset: offset, payload_offset: offset + RECORD_HEADER_LEN_U64,
            payload_len: record.payload_len, sequence, payload_checksum: record.payload_checksum,
        };
        Self {
            install: InventoryInstall { destination, digest: frame.digest },
            checksum: ObjectDigest::compute(payload, &DomainTag::ReadVerify.derive_key()),
            header: frame.header, footer: frame.footer, trailer: frame.trailer,
        }
    }

    fn parts<'a>(&'a self, payload: &'a [u8]) -> [IoSlice<'a>; 4] {
        assert_eq!(payload.len() as u64, self.install.destination.payload_len);
        [IoSlice::new(&self.header), IoSlice::new(payload), IoSlice::new(&self.footer), IoSlice::new(&self.trailer)]
    }
}

#[cfg(target_os = "linux")]
impl RawBodyBatch {
    pub(crate) fn prior_key(&self) -> RawBodyKey { RawBodyKey(Arc::downgrade(&self.hold)) }
    pub(crate) fn file(&self) -> &File { &self.file }
    pub(crate) fn offset(&self) -> u64 { self.hold.range.start }

    pub(crate) fn parts<'a>(&'a self, objects: &'a [(ObjectKey, &[u8], &[u8])]) -> Vec<IoSlice<'a>> {
        static ZERO: [u8; raw_span::ALIGN as usize] = [0; raw_span::ALIGN as usize];
        let mut parts = Vec::with_capacity(self.frames.len() * 5 - 1);
        let mut at = self.offset();
        for (frame, bytes) in self.frames.iter().zip(objects.iter().flat_map(|&(_, body, wire)| [body, wire])) {
            let dest = frame.install.destination;
            if dest.record_offset > at {
                parts.push(IoSlice::new(&ZERO[..(dest.record_offset - at) as usize]));
            }
            parts.extend(frame.parts(bytes));
            at = dest.record_offset + LocalObjectStore::checked_record_total_len_u64(dest.payload_len);
        }
        parts
    }
}

#[cfg(target_os = "linux")]
fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

pub(super) fn allowed_key(key: ObjectKey) -> bool {
    static NAMES: OnceLock<raw_inventory_wire::DetachedNames> = OnceLock::new();
    NAMES.get_or_init(|| raw_inventory_wire::DetachedNames::new(
        crate::pool::Pool::canonical_root_key().as_bytes32(),
        crate::pool::canonical_root_receipt_key().as_bytes32(),
    )).allows(key.as_bytes32())
}

// A retaining fold may have to replay an interrupted append rather than
// verify a zero stop. Never promote that observation into a clean stop:
// rebake, retirement, and new append still need their own evidence.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(super) struct RecoveredStop {
    pub(super) epoch: u64,
    pub(super) frontier: (u64, u64),
    pub(super) header: [u8; RECORD_HEADER_LEN],
}

#[cfg(target_os = "linux")]
impl LocalObjectStore {
    fn recovered_header(&self, active: raw_span::Active) -> Option<[u8; RECORD_HEADER_LEN]> {
        self.recovered_stop.as_ref().filter(|stop| {
            stop.epoch == active.epoch() && stop.frontier == (self.current_offset, self.next_sequence)
        }).map(|stop| stop.header)
    }

    fn detached_raw_span(&self) -> Option<raw_span::Active> {
        // A posted append grants disjoint placement, not an inventory
        // transition. Even a completed provider request must join first.
        self.detached_raw_context().filter(|_| {
            self.hosted_prefix_hold.is_none() && self.hosted_checkpoint_hold.is_none()
                && self.raw_checkpoint_authority_ready()
        })
    }

    fn detached_raw_placement_span(&self) -> Option<(raw_span::Active, Option<&super::host_checkpoint::AppendExclusion>)> {
        if let Some(span) = self.detached_raw_span() { return Some((span, None)); }
        let span = self.detached_raw_context()?;
        let append = self.hosted_prior_exclusion()?;
        (!append.has_prior_body && self.raw_checkpoint_authority_context_ready() && self.raw_checkpoint_authority_clean())
            .then_some((span, Some(append)))
    }

    fn detached_raw_context(&self) -> Option<raw_span::Active> {
        self.raw_span.filter(|active| {
            active.held_workspace().is_none()
                && self.raw_receipt_selection.is_some_and(|selection| selection.receipt().is_some())
                && self.raw_mirror_omissions.is_empty()
                && self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| gate.allows_mutation())
                && !self.raw_span_transition_uncertain
                && self.compression_config.is_none()
                && self.fault_injection_config.is_none()
                && self.prepared_receipt_activation.is_none()
                && self.funded_prefix_end.is_none()
        })
    }

    pub(crate) fn raw_body_slots_available(&self, key: ObjectKey, receipt: ObjectKey) -> bool {
        [key, receipt].into_iter().all(|key| {
            allowed_key(key) && !self.raw_bodies.contains_key(key)
                && self.hosted_prefix_hold.as_ref().is_none_or(|hold| !hold.keys.contains(&key))
                && self.hosted_checkpoint_hold.as_ref().is_none_or(|hold| !hold.keys.contains(&key))
                && self.location_of(key).is_none() && self.version_locations(key).is_empty()
                && !self.raw_named_birth_held(key)
        })
    }

    /// Rediscover the original independent WRITE under the current Store
    /// frontier. The caller must prevent its collection until the join.
    pub(crate) fn certify_prior_body(&self, key: &RawBodyKey) -> Option<RawPriorBody> {
        if self.pool_raw_mutation_allowed.as_ref()?.host_selecting() { return None; }
        let span = self.detached_raw_span()?;
        let prior = RawPriorBody {
            hold: key.0.clone(), span: span.selector(), receipt: self.raw_receipt_selection?,
            generation: self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK,
            frontier: (self.current_offset, self.next_sequence), ceiling: self.raw_bodies.births.end,
        };
        self.raw_prior_body_disjoint(&prior, false, self.current_offset..self.current_offset,
            self.next_sequence, &[]).then_some(prior)
    }

    pub(super) fn raw_prior_body_disjoint(&self, prior: &RawPriorBody, bound: bool,
        replay: Range<u64>, first: u64, names: &[ObjectKey],
    ) -> bool {
        let Some(span) = self.detached_raw_context() else { return false; };
        let Some(hold) = prior.hold.upgrade() else { return false; };
        let mut live = self.raw_bodies.held.iter().filter(|entry| entry.hold.strong_count() != 0);
        let Some(entry) = live.next() else { return false; };
        let phase = if bound { BODY_BOUND } else { BODY_WRITE };
        !entry.selected && entry.hold.ptr_eq(&prior.hold) && entry.range == hold.range && live.next().is_none()
            && hold.phase.load(Ordering::Acquire) == phase
            && prior.frontier == (replay.start, first)
            && (bound || prior.frontier == (self.current_offset, self.next_sequence))
            && span.selector() == prior.span && self.raw_receipt_selection == Some(prior.receipt)
            && (self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK) == prior.generation
            && hold.births.end <= prior.ceiling && self.raw_bodies.births.end == prior.ceiling && prior.ceiling <= first
            && span.excludes_checkpoint_range(&hold.range, self.capacity_bytes())
            && (hold.range.end <= replay.start || replay.end <= hold.range.start)
            && !names.iter().any(|key| hold.keys.contains(key))
            && hold.keys.iter().all(|key| self.location_of(*key).is_none() && self.version_locations(*key).is_empty())
    }

    pub(crate) fn raw_body_batch_image_bytes(objects: &[(ObjectKey, &[u8], &[u8])]) -> Result<u64> {
        let mut end = 0u64;
        for len in objects.iter().flat_map(|&(_, body, wire)| [body.len(), wire.len()]) {
            end = end.checked_next_multiple_of(raw_span::ALIGN)
                .and_then(|at| at.checked_add(frame_bytes(len as u64).ok()?)).ok_or(StoreError::NoSpace)?;
        }
        Ok(end)
    }

    pub(crate) fn hosted_runway_quiescent(&self) -> bool {
        self.detached_raw_span().is_some() && self.raw_bodies.unselected().0 == 0
            && !self.raw_read_pins_active() && self.commit_group.current_is_empty() && !self.intent_log_tx_open
    }

    /// Observation only. Other live reservations may still own this
    /// frontier. The actual refill separately rechecks total quiescence.
    pub(crate) fn hosted_delta_pressure(&self) -> bool {
        self.detached_raw_span().is_some_and(|active| !self.raw_body_runway_fits(active, Self::max_hosted_grant()))
    }

    pub(crate) fn hosted_runway_due(&self, protected_append: u64) -> bool {
        let Some(active) = self.detached_raw_span() else { return false; };
        let batch = Self::max_hosted_grant();
        let Some(floor) = protected_append.checked_add(raw_span::ACTIVATION_DATA_FLOOR) else { return false; };
        self.hosted_stop_due(active) || (!self.raw_body_runway_fits(active, batch)
            && !self.refused_hosted_runway(active, batch, floor))
    }

    fn hosted_stop_due(&self, active: raw_span::Active) -> bool {
        active.has_empty_checkpoint(self.current_offset)
            && self.hosted_empty_stop != Some(super::host_checkpoint::EmptyStop::for_span(active))
    }

    fn raw_body_runway_fits(&self, active: raw_span::Active, batch: u64) -> bool {
        // The soft watermark must not ask a tight successor to fold
        // again before it has spent any of the grant it just gained.
        let slots = if self.raw_bodies.tight_runway { 1 } else { LOW_SLOTS };
        let ahead = slots as u64 * batch;
        let (held, bytes) = self.raw_bodies.unselected();
        self.raw_bodies.gap_epoch == active.epoch()
            && self.raw_bodies.free_births() >= (slots * raw_span_wire::MAX_DELTA_ROWS) as u64
            && active.delta_count() + held + slots <= raw_span_wire::MAX_DELTAS
            && active.delta_recovery_bytes() + bytes + ahead <= raw_span_wire::MAX_DELTA_RECOVERY_BYTES
            && self.raw_bodies.gaps.find(ahead).is_some()
    }

    fn refused_hosted_runway(&self, active: raw_span::Active, bytes: u64, floor: u64) -> bool {
        self.raw_bodies.refused.is_some_and(|quote| {
            quote.span == active.selector() && quote.stop == self.current_offset
                && quote.bytes <= bytes && quote.floor <= floor
        })
    }

    fn max_hosted_grant() -> u64 {
        (crate::host_io::MAX_IMAGE as u64).next_multiple_of(raw_span::ALIGN) + 2 * raw_span::ALIGN
    }

    /// Fund the next batch from the existing warm span. This observes
    /// credit only: no inventory walk, selector I/O, or append-floor debit.
    #[doc(hidden)]
    pub fn raw_hosted_runway_ready(&self, protected_append: u64) -> bool {
        let Some((active, append)) = self.detached_raw_placement_span() else { return false; };
        let (held, bytes) = self.raw_bodies.unselected();
        let batch = Self::max_hosted_grant();
        held < MAX_HELD && append.is_none_or(|hold| held == 0 && self.raw_bodies.births.end <= hold.births.start)
            && self.raw_bodies.gap_epoch == active.epoch()
            && self.raw_bodies.free_births() >= raw_span_wire::MAX_DELTA_ROWS as u64
            && active.delta_count() + held < raw_span_wire::MAX_DELTAS
            && active.delta_recovery_bytes() + bytes + batch <= raw_span_wire::MAX_DELTA_RECOVERY_BYTES
            && self.raw_bodies.gaps.find(batch).is_some()
            && self.pool_member_append_capacity().is_some_and(|(capacity, free)| {
                data_append_credit(capacity, free) >= protected_append
            })
    }

    /// Startup or quiescent maintenance only. `protected_append` is the
    /// outstanding Data credit on this member, in addition to its control
    /// reserve. Normal reservation can consume only the resulting runway.
    #[doc(hidden)]
    pub fn prepare_raw_hosted_runway(&mut self, max_install_bytes: usize, protected_append: u64) -> Result<bool> {
        self.ensure_writable("prepare hosted raw runway")?;
        self.ensure_pool_raw_mutation_allowed()?;
        if !(1..=crate::host_io::MAX_IMAGE).contains(&max_install_bytes) { return Ok(false); }
        self.raw_bodies.enabled = true;
        let Some(active) = self.detached_raw_span() else { return Ok(false); };
        if !self.hosted_runway_quiescent() || !self.can_reuse_dependency_barrier(self.next_sequence) {
            return Ok(false);
        }
        self.raw_bodies.reap();
        let batch = (max_install_bytes as u64).next_multiple_of(raw_span::ALIGN) + 2 * raw_span::ALIGN;
        let floor = raw_span::ACTIVATION_DATA_FLOOR.checked_add(protected_append).ok_or(StoreError::NoSpace)?;
        if self.raw_body_runway_fits(active, batch) {
            return self.prepare_hosted_empty_stop();
        }
        // Only a dedicated refill buys more births; an ordinary inventory
        // replacement preserves the remainder of an already paid tranche.
        let first = self.next_sequence;
        let next = first.checked_add(BIRTH_TRANCHE).filter(|&n| n < u64::MAX).ok_or(StoreError::NoSpace)?;
        let Some(range) = self.refill_raw_body_pairs(active, next, batch, floor)? else {
            return if self.hosted_stop_due(active) { self.prepare_hosted_empty_stop() } else { Ok(false) };
        };
        self.raw_bodies.births = first..next;
        self.accept_hosted_checkpoint_runway(range);
        self.prepare_hosted_empty_stop()
    }

    /// The caller already proved this whole candidate append window free
    /// of retained bytes and its new descriptor. Give back only surplus;
    /// the ordinary operation keeps its previous headroom and strict gain.
    pub(super) fn carve_hosted_checkpoint_runway(
        &self, window: &mut Range<u64>, width_floor: u64, projected_records: usize,
        retired: &[Range<u64>],
    ) -> Option<Range<u64>> {
        if !self.raw_bodies.enabled || !self.hosted_runway_quiescent()
            || self.raw_bodies.free_births() < (LOW_SLOTS * raw_span_wire::MAX_DELTA_ROWS) as u64
            || self.raw_bodies.births.end > self.next_sequence
            || projected_records > raw_inventory_wire::NATIVE_MAX_RECORDS - self.raw_bodies.free_births() as usize
        { return None; }
        let batch = Self::max_hosted_grant();
        let cap = ROTATION_SLOTS as u64 * batch;
        // A proved omission supplies a preference, not new free space.
        // Keep the new stop at the planned window start. The entire suffix
        // has already been excluded from all successor records and metadata.
        if let Some(at) = window.start.checked_add(width_floor).and_then(|floor| {
            retired.iter().filter(|old| floor <= old.start && old.end <= window.end
                && window.end - old.start <= cap).map(|old| old.start).min()
        }) {
            let end = window.end;
            window.end = at;
            return Some(at..end);
        }
        let carve = (window.end - window.start).saturating_sub(width_floor)
            .min(cap) / raw_span::ALIGN * raw_span::ALIGN;
        // A selected ordinary retirement can leave a tight successor,
        // just like a dedicated refill. Keep its exact append floor and
        // donate even one full grant if the existing tranche can pay it.
        if carve < batch { return None; }
        let end = window.end;
        window.end -= carve;
        Some(window.end..end)
    }

    /// Price the aligned shape of a nominated sole pair. This has no
    /// authority until the caller verifies the exact pair and selects its
    /// omission. All bytes, including two new metadata pages, must fit in
    /// the already-proved successor window.
    pub(super) fn hosted_retired_pair_range(&self, active: raw_span::Active,
        body: ObjectLocation, receipt: ObjectLocation) -> Option<Range<u64>> {
        let start = body.record_offset;
        if active.epoch() == 0 || !self.raw_bodies.enabled || start % raw_span::ALIGN != 0
            || body.sequence.checked_add(1) != Some(receipt.sequence)
            || receipt.sequence >= self.raw_bodies.births.start
            || start.checked_add(round_frame(body.payload_len).ok()?) != Some(receipt.record_offset)
        { return None; }
        let image_end = receipt.record_offset.checked_add(round_frame(receipt.payload_len).ok()?)?;
        if image_end - start > Self::max_hosted_grant() - 2 * raw_span::ALIGN { return None; }
        let end = image_end.checked_add(2 * raw_span::ALIGN)?;
        (end <= self.capacity_bytes() && (end <= active.start || active.end <= start)).then_some(start..end)
    }

    pub(super) fn accept_hosted_checkpoint_runway(&mut self, range: Range<u64>) {
        let active = self.raw_span.expect("settled hosted runway inventory");
        debug_assert!(active.excludes_checkpoint_range(&range, self.capacity_bytes()));
        // Expired holds belong to the previous map. In particular they
        // must not be returned by `reap` to the successor's certified gap.
        self.raw_bodies.held.retain(|entry| entry.hold.strong_count() != 0);
        self.raw_bodies.tight_runway = range.end - range.start < LOW_SLOTS as u64 * Self::max_hosted_grant();
        self.raw_bodies.gaps = Gaps::default();
        self.raw_bodies.gaps.insert(range);
        self.raw_bodies.gap_epoch = active.epoch();
        self.raw_bodies.refused = None;
    }

    /// Pool binds the receipt before entering. The Store chooses every byte
    /// address, and funds both record births and one delta page before issue.
    pub(crate) fn reserve_raw_body_batch(
        &mut self, objects: &[(ObjectKey, &[u8], &[u8])],
    ) -> Result<Option<RawBodyBatch>> {
        self.ensure_writable("reserve detached raw objects")?;
        if self.detached_raw_placement_span().is_none() { return Ok(None); }
        self.raw_bodies.reap();
        let Some((span, append)) = self.detached_raw_placement_span() else { return Ok(None); };
        if span.epoch() == 0 || self.raw_bodies.gap_epoch != span.epoch() { return Ok(None); }
        if !(1..=3).contains(&objects.len()) { return Ok(None); }
        let mut keys = Vec::with_capacity(objects.len() * 2);
        for &(key, body, wire) in objects {
            let receipt = crate::pool::placement_receipt_object_key(key);
            if keys.contains(&key) || keys.contains(&receipt) || key == receipt
                || !self.raw_body_slots_available(key, receipt)
                || body.len() as u64 > self.options.max_object_bytes() || wire.len() as u64 > self.options.max_object_bytes()
            {
                return Ok(None);
            }
            keys.extend([key, receipt]);
        }
        let image = Self::raw_body_batch_image_bytes(objects)?;
        if image > crate::host_io::MAX_IMAGE as u64 { return Ok(None); }
        let records = image.next_multiple_of(raw_span::ALIGN);
        let bytes = records + 2 * raw_span::ALIGN;
        let (held, held_bytes) = self.raw_bodies.unselected();
        if held >= MAX_HELD || span.delta_count() + held >= raw_span_wire::MAX_DELTAS
            || self.raw_bodies.free_births() < keys.len() as u64
            || span.delta_recovery_bytes() + held_bytes + bytes > raw_span_wire::MAX_DELTA_RECOVERY_BYTES
            || span.selector().generation.checked_add(held as u64 + 1).is_none()
        {
            return Ok(None);
        }
        let Some(range) = self.raw_bodies.gaps.find(bytes) else { return Ok(None); };
        let first = self.raw_bodies.births.start;
        let Some(next) = first.checked_add(keys.len() as u64) else { return Ok(None); };
        // The entire grant includes its future descriptor and inventory
        // pages. The whole grant is outside the replay window and funded
        // below the ordinary allocator, including during a parked append.
        if !span.excludes_checkpoint_range(&range, self.capacity_bytes())
            || self.raw_bodies.births.end > self.next_sequence
            || append.is_some_and(|hold| {
                held != 0 || range.start < hold.replay.end && hold.replay.start < range.end
                    || self.raw_bodies.births.end > hold.births.start
            })
        { return Ok(None); }
        let file = self.current_file.try_clone()
            .map_err(|error| io_error("retain detached raw member", &self.root, error))?;
        self.raw_bodies.births.start = next;
        self.raw_bodies.gaps.take(&range);
        let mut at = range.start;
        let mut frames = Vec::with_capacity(keys.len());
        for ((key, birth), payload) in keys.iter().copied().zip(first..)
            .zip(objects.iter().flat_map(|&(_, body, wire)| [body, wire]))
        {
            frames.push(BodyFrame::new(key, birth, at, payload));
            at += round_frame(payload.len() as u64)?;
        }
        let metadata = range.start + records;
        let hold = Arc::new(Hold { range: range.clone(), keys, births: first..next, phase: AtomicU8::new(BODY_WRITE) });
        self.raw_bodies.held.push(Held { range, hold: Arc::downgrade(&hold), selected: false });
        Ok(Some(RawBodyBatch { hold, file, frames, metadata }))
    }

    fn refill_raw_body_pairs(&mut self, active: raw_span::Active, next: u64, bytes: u64, append_floor: u64) -> Result<Option<Range<u64>>> {
        if self.raw_read_pins_active() || !self.can_reuse_dependency_barrier(self.next_sequence) {
            return Ok(None);
        }
        let Some(quote) = self.quote_refill(active, bytes, append_floor) else { return Ok(None); };
        let Some(geometry) = quote.plan(active, self.capacity_bytes(),
            &self.history.read().unwrap(), self.raw_bodies.ranges(), false)? else {
            self.raw_bodies.refused = Some(quote);
            return Ok(None);
        };
        let payload = raw_inventory::encode(raw_inventory::Layout::for_member(self.capacity_bytes()),
            &self.index.read().unwrap(), &self.history.read().unwrap(), &self.retired_raw_births.read().unwrap(),
            next, &self.raw_mirror_omissions)?.filter(|payload| payload.len() == geometry.inventory_bytes)
            .ok_or_else(|| invalid("hosted runway inventory changed after quoting its encoded size"))?;
        let transition = active.checkpoint_transition(geometry.descriptor, geometry.window, payload, self.capacity_bytes())?;
        if !self.advance_raw_body_read_generation(false) { return Ok(None); }
        let path = self.root.clone();
        let result = RawPositionedIo::SingleAttempt.sync_data(&self.current_file)
            .map_err(|error| io_error("sync detached raw checkpoint predecessor", &path, error))
            .and_then(|_| RawBodyRefill::check_recovered_header(&self.current_file, &path,
                self.current_offset, self.recovered_header(active)))
            .and_then(|interrupted| self.verify_raw_checkpoint_predecessor(active, true, interrupted))
            .and_then(|_| self.sync_with_raw_transition(&path, true, "refill detached raw inventory",
                Some(transition), Vec::new(), RawPositionedIo::SingleAttempt, None));
        if let Err(error) = result {
            self.fence_raw_checkpoint_predecessor();
            return Err(error);
        }
        self.next_sequence = next;
        Ok(Some(geometry.runway))
    }

    fn quote_refill(&mut self, active: raw_span::Active, bytes: u64, floor: u64) -> Option<RunwayQuote> {
        if self.refused_hosted_runway(active, bytes, floor) { return None; }
        let quote = RunwayQuote { span: active.selector(), stop: self.current_offset, bytes, floor };
        if self.receipt_bound_physical_lifetimes.len() > raw_inventory_wire::NATIVE_MAX_RECORDS - BIRTH_TRANCHE as usize {
            self.raw_bodies.refused = Some(quote);
            return None;
        }
        Some(quote)
    }

    pub(crate) fn hosted_retaining_refill_eligible(&self, protected_append: u64) -> bool {
        let Some(active) = self.detached_raw_span() else { return false; };
        let Some(floor) = raw_span::ACTIVATION_DATA_FLOOR.checked_add(protected_append) else { return false; };
        let batch = Self::max_hosted_grant();
        self.can_reuse_dependency_barrier(self.next_sequence) && self.raw_intent_shadow.is_empty()
            && self.raw_bodies.ranges().next().is_none() && !self.raw_body_runway_fits(active, batch)
            && !self.refused_hosted_runway(active, batch, floor)
    }

    /// Ordinary immutable reads need not drain: this fold moves no frame,
    /// drops no history, and admits no mutation until exact activation.
    pub(crate) fn prepare_raw_body_refill(&mut self, protected_append: u64) -> Result<Option<RawBodyRefill>> {
        self.ensure_writable("reserve retaining raw refill")?;
        self.ensure_pool_raw_mutation_allowed()?;
        let Some(active) = self.detached_raw_span() else { return Ok(None); };
        if !self.can_reuse_dependency_barrier(self.next_sequence) || !self.raw_intent_shadow.is_empty()
            || self.raw_bodies.ranges().next().is_some()
        { return Ok(None); }
        self.raw_bodies.enabled = true;
        self.raw_bodies.reap();
        let batch = Self::max_hosted_grant();
        if self.raw_body_runway_fits(active, batch) { return Ok(None); }
        let floor = raw_span::ACTIVATION_DATA_FLOOR.checked_add(protected_append).ok_or(StoreError::NoSpace)?;
        let next_birth = self.next_sequence.checked_add(BIRTH_TRANCHE).filter(|&n| n < u64::MAX).ok_or(StoreError::NoSpace)?;
        let Some(quote) = self.quote_refill(active, batch, floor) else { return Ok(None); };
        let receipt = self.raw_receipt_selection.ok_or_else(|| invalid("missing retaining refill receipt selector"))?;
        let owner = Arc::clone(self.pool_raw_mutation_allowed.as_ref().ok_or_else(|| invalid("missing retaining refill owner"))?);
        let Some(file) = self.lend_maintenance_file()? else { return Ok(None); };
        if !owner.acquire(PhysicalDuty::Retain) { return Ok(None); }
        // Closing the old generation invalidates new acquisitions from
        // captured sources, but preserves outstanding readers' pin counts.
        if !self.advance_raw_body_read_generation(true) {
            owner.release(PhysicalDuty::Retain);
            return Ok(None);
        }
        Ok(Some(RawBodyRefill {
            owner, file, path: self.root.clone(), active, receipt, limit: self.capacity_bytes(),
            segment: self.current_segment_id,
            frontier: (self.current_offset, self.next_sequence),
            recovered_header: self.recovered_header(active),
            next_birth, quote, share_append: false, state: RefillState::Reserved, index: Arc::clone(&self.index), history: Arc::clone(&self.history),
            retired: Arc::clone(&self.retired_raw_births), generation: Arc::clone(&self.raw_read_generation),
            expected_generation: self.raw_read_generation.load(Ordering::Acquire) & !RawReadLease::PIN_MASK,
            joined: false,
        }))
    }

    pub(crate) fn join_raw_body_refill(&mut self, mut job: RawBodyRefill) -> Result<()> {
        if !job.current() || !self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &job.owner))
            || self.raw_span.is_none_or(|active| active.selector() != job.active.selector() || active.identity() != job.active.identity())
            || self.raw_receipt_selection != Some(job.receipt) || (self.current_offset, self.next_sequence) != job.frontier
            || self.capacity_bytes() != job.limit || self.current_segment_id != job.segment
            || !Arc::ptr_eq(&self.index, &job.index) || !Arc::ptr_eq(&self.history, &job.history)
            || !Arc::ptr_eq(&self.retired_raw_births, &job.retired) || !Arc::ptr_eq(&self.raw_read_generation, &job.generation)
        { return Err(invalid("retaining refill lost its exact live member")); }
        let (next, runway) = match std::mem::replace(&mut job.state, RefillState::Started) {
            RefillState::Activated(next, runway) => (next, runway),
            RefillState::Refused => {
                // No I/O was issued. Suppress only the same or a stricter
                // request at this exact stop, without burning births.
                self.raw_bodies.refused = Some(job.quote);
                job.joined = true;
                job.owner.release(PhysicalDuty::Retain);
                return Ok(());
            }
            _ => return Err(invalid("retaining refill has no terminal outcome")),
        };
        next.verify_settled_selectors(&self.current_file, &self.root)?;
        job.receipt.verify_checkpoint_predecessor(&self.current_file, &self.root)?;
        RawBodyRefill::verify_stop(&self.current_file, &self.root, next.start)?;
        self.current_offset = next.start;
        self.raw_span = Some(next);
        self.next_sequence = job.next_birth;
        self.raw_bodies.births = job.frontier.1..job.next_birth;
        self.accept_hosted_checkpoint_runway(runway);
        self.hosted_empty_stop = Some(super::host_checkpoint::EmptyStop::for_span(next));
        job.joined = true;
        job.owner.release(PhysicalDuty::Retain);
        Ok(())
    }

    pub(super) fn advance_raw_body_read_generation(&self, preserve_pins: bool) -> bool {
        // EXCLUSIVE can be an ordinary non-moving read, not only a
        // relocating publisher. Never advance the latter's frozen stamp.
        if self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| {
            gate.parked() && !gate.owns(PhysicalDuty::Retain)
        }) { return false; }
        self.raw_read_generation.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            (preserve_pins || state & RawReadLease::PIN_MASK == 0)
                .then(|| state.checked_add(RawReadLease::PIN_MASK + 1)).flatten()
        }).is_ok()
    }

    /// Rebase this exact joined install onto the current span. The caller
    /// owns the exclusive selector ticket across all hosted barriers.
    pub(crate) fn stage_raw_body_batch(&mut self, pair: &RawBodyBatch, witness: &[u8])
        -> Result<(RawBodySelection, crate::host_io::Barrier)>
    {
        self.ensure_writable("select detached raw objects")?;
        let active = self.detached_raw_span().ok_or_else(|| invalid("detached bodies lost Store publication authority"))?;
        let phase = pair.hold.phase.load(Ordering::Acquire);
        if !matches!(phase, BODY_WRITE | BODY_AFTER_APPEND)
            || !self.raw_bodies.owns(&pair.hold) || active.delta_count() >= raw_span_wire::MAX_DELTAS
            || !active.excludes_checkpoint_range(&pair.hold.range, self.capacity_bytes())
        {
            return Err(invalid("detached bodies lost their exact selection grant"));
        }
        let mut additions = BTreeMap::new();
        let mut lifetimes = Vec::with_capacity(pair.frames.len());
        for frame in &pair.frames {
            let loc = frame.install.destination;
            let lifetime = ReceiptBoundPhysicalLifetime::from_location(loc.key, loc);
            if self.location_of(loc.key).is_some() || !self.version_locations(loc.key).is_empty()
                || self.receipt_bound_physical_lifetimes.contains_key(&lifetime.reclaim_object_id)
            {
                return Err(invalid("detached pair lost its exact vacant placement"));
            }
            additions.insert(loc.key, loc);
            lifetimes.push(lifetime);
        }
        let limit = self.capacity_bytes();
        let payload = raw_inventory::encode_delta(raw_inventory::Layout::for_member(limit), self.raw_bodies.births.end, &additions)?;
        let transition = active.delta_transition(pair.metadata, payload, limit)?;
        if self.raw_read_generation.load(Ordering::Acquire)
            .checked_add(RawReadLease::PIN_MASK + 1).is_none()
        {
            return Err(invalid("detached pair exhausted raw read generations"));
        }
        // Validate the frame structure and original independent digest on
        // the immutable gather. After sync the worker compares the entire
        // gathered image byte-for-byte, including gaps and frame trailers.
        for frame in &pair.frames {
            let dest = frame.install.destination;
            let slice = |start: u64, end: u64| -> Result<&[u8]> {
                let index = |offset: u64| offset.checked_sub(pair.offset())
                    .and_then(|n| usize::try_from(n).ok()).ok_or_else(|| invalid("invalid hosted frame start"));
                witness.get(index(start)?..index(end)?).ok_or_else(|| invalid("short hosted frame"))
            };
            let bytes = slice(dest.record_offset, dest.payload_offset)?.try_into()
                .map_err(|_| invalid("short hosted header"))?;
            let (header, range) = Self::decode_indexed_raw_header(bytes, dest, limit, RawFrameFormat::PoolCurrent)?;
            let payload = slice(range.payload_offset, range.payload_end_offset)?;
            let mut trailer = slice(range.payload_end_offset, range.end_offset)?;
            let digest = verify_stored_record_tail(&mut trailer, &self.root, dest.segment_id,
                header, bytes, range, payload, Some(dest))?;
            validate_location_header(dest, header)?;
            if digest != Some(frame.install.digest) || !trailer.is_empty() {
                return Err(invalid("hosted frame differs from inventory witness"));
            }
        }
        let receipt = self.raw_receipt_selection.ok_or_else(|| invalid("missing hosted receipt selector"))?;
        let plan = transition.prepare_barrier(receipt, &self.root)?;
        pair.hold.phase.compare_exchange(phase, BODY_SELECTING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| invalid("raw body placement changed before selection"))?;
        Ok((RawBodySelection { transition, lifetimes, hold: Arc::clone(&pair.hold) }, plan))
    }

    /// Each selecting write gets a distinct turn. The first turn requires
    /// the verified inventory and both old witnesses; the second requires
    /// exactly one verified new choice and the remaining old witness.
    pub(crate) fn raw_body_choice(&self, batch: &RawBodyBatch, selected: &RawBodySelection,
        second: bool) -> Result<crate::host_io::Barrier>
    {
        if !Arc::ptr_eq(&batch.hold, &selected.hold) || !self.raw_bodies.owns(&selected.hold)
            || self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| !gate.owns(PhysicalDuty::Selector))
        {
            return Err(invalid("raw body selection lost its exact physical grant"));
        }
        selected.transition.choice_barrier(second, &self.root)
    }

    pub(crate) fn finish_raw_body_batch(&mut self, pair: &RawBodyBatch, selected: RawBodySelection) -> Result<()> {
        if !Arc::ptr_eq(&pair.hold, &selected.hold) || !self.raw_bodies.owns(&selected.hold)
            || self.pool_raw_mutation_allowed.as_ref().is_some_and(|gate| !gate.owns(PhysicalDuty::Selector))
        {
            return Err(invalid("raw body selection lost its exact physical grant"));
        }
        // The match on SecondChoice in collect_host_body includes readback
        // of both sectors. No further member I/O under the owner.
        // No old address is moved or freed. Existing reads may finish, but
        // a predecessor view may not resolve names installed below its cut.
        if !self.advance_raw_body_read_generation(true) {
            return Err(invalid("detached batch exhausted raw read generations"));
        }
        self.raw_span = Some(selected.transition.next);
        let lifetimes = selected.lifetimes;
        self.raw_bodies.held.iter_mut().find(|entry| entry.hold.as_ptr() == Arc::as_ptr(&pair.hold))
            .expect("selected exact raw pair grant").selected = true;
        {
            let mut history = self.history.write().unwrap();
            for frame in &pair.frames {
                let loc = frame.install.destination;
                history.insert(loc.key, vec![loc]);
            }
        }
        // Both keys become visible to a hosted pair lookup under one index lock.
        let (live_objects, live_bytes) = pair.frames.iter().map(|frame| frame.install.destination)
            .filter(|loc| !is_stats_internal_key(loc.key)).fold((0, 0), |(n, bytes), loc| (n + 1, bytes + loc.payload_len));
        self.stats_live_objects += live_objects;
        self.stats_live_bytes += live_bytes;
        let mut index = self.index.write().unwrap();
        for (frame, lifetime) in pair.frames.iter().zip(lifetimes) {
            let loc = frame.install.destination;
            index.insert(loc.key, loc);
            self.receipt_bound_physical_lifetimes.insert(lifetime.reclaim_object_id, lifetime);
            self.checksums.insert(loc.key, frame.checksum);
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct RawBodySelection {
    transition: raw_span::Transition,
    lifetimes: Vec<ReceiptBoundPhysicalLifetime>,
    hold: Arc<Hold>,
}

#[cfg(target_os = "linux")]
fn frame_bytes(payload_len: u64) -> Result<u64> {
    payload_len.checked_add(crate::record_wire::record_overhead_for_format(RECORD_FORMAT_VERSION))
        .ok_or(StoreError::NoSpace)
}

#[cfg(target_os = "linux")]
fn round_frame(payload_len: u64) -> Result<u64> {
    frame_bytes(payload_len)?.checked_next_multiple_of(raw_span::ALIGN).ok_or(StoreError::NoSpace)
}

#[cfg(all(test, target_os = "linux"))]
#[path = "raw_body_tests.rs"]
mod tests;

#[cfg(all(test, target_os = "linux"))]
impl RawBodyBatch {
    pub(crate) fn test_frame_locations(&self) -> impl Iterator<Item = ObjectLocation> + '_ {
        self.frames.iter().map(|frame| frame.install.destination)
    }
}

#[cfg(all(test, target_os = "linux"))]
impl LocalObjectStore {
    pub(crate) fn test_hosted_replay_window(&self) -> Range<u64> {
        let span = self.raw_span.unwrap();
        span.start..span.end
    }

    pub(crate) fn test_hosted_span_copies(&self) -> [[u8; raw_span_wire::SELECTOR_LEN]; 2] {
        [raw_span::SELECTOR, raw_span::SELECTOR + raw_span::ALIGN].map(|at| {
            let mut bytes = [0; raw_span_wire::SELECTOR_LEN];
            self.current_file.read_exact_at(&mut bytes, at).unwrap();
            bytes
        })
    }
}
