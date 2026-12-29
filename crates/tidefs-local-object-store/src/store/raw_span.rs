// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Raw member span publication. Selector sectors and span descriptors are
//! metadata, not record space. A prepared descriptor has no authority until
//! the fixed selector names its exact bytes. A checkpoint terminates the
//! descriptor walk and replaces prefix replay with an exact record inventory.

use super::{io_error, BlockStoreIdentity, RawPositionedIo, Result, StoreError, RECORD_HEADER_LEN_U64};
use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub(super) use super::raw_receipt_wire::{ALIGN, DATA_START, SPAN_SELECTOR as SELECTOR};
// A seal leaves a terminal header, aligns the descriptor, then starts the
// next span one sector after it. Use this bound before a separate barrier.
pub(super) const MAX_SEAL_GAP: u64 = RECORD_HEADER_LEN_U64 + 2 * ALIGN - 1;
// Do not pay for a pressure copy unless it reopens a useful data window.
// This is a placement floor, not a quote or promise for the next write.
pub(super) const ACTIVATION_DATA_FLOOR: u64 = 1024 * 1024;
pub(super) const CHECKPOINT_PREDECESSOR_CHANGED: &str = "raw checkpoint predecessor selection changed";

pub(super) use super::raw_span_wire::{MAX_CHECKPOINT_BYTES, TARGET};

/// A soft data target for ordinary pressure, in the same units as the
/// exact append window (including its reserve and stop). Tiny members do
/// not try to buy more than the data portion of half their region.
pub(super) fn ordinary_follow_on_width(capacity: u64) -> u64 {
    use super::raw_span_wire::data_append_credit;
    let target = TARGET.min(data_append_credit(capacity, capacity / 2));
    (capacity - data_append_credit(capacity, capacity))
        .saturating_add(RECORD_HEADER_LEN_U64).saturating_add(target)
}
use super::raw_span_wire::{
    descriptor_parent, inventory_end, select_pair, successor, valid_window, Chain, Selector, Step, DESCRIPTOR_LEN,
    SELECTOR_LEN, MAX_DELTAS,
};

#[cfg(test)]
use super::raw_span_wire::{seal, DESCRIPTOR_BODY_LEN};

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

fn selector_seal(selection: Selector, id: BlockStoreIdentity) -> Option<[u8; 32]> {
    if selection.generation <= 1 || selection.tip.offset == 0 {
        return None;
    }
    selection.encode(id).last_chunk::<32>().copied()
}

type SelectorBytes = [[u8; SELECTOR_LEN]; 2];

fn read_span_copies(file: &File, path: &Path) -> Result<SelectorBytes> {
    let mut copies = [[0; SELECTOR_LEN]; 2];
    for (bytes, at) in copies.iter_mut().zip([SELECTOR, SELECTOR + ALIGN]) {
        RawPositionedIo::SingleAttempt.read_at(file, bytes, at)
            .map_err(|source| io_error("read raw span selector", path, source))?;
    }
    Ok(copies)
}

/// The exact bytes of both copies, including any invalid mate. Do not
/// compare just the surviving selector on readback.
pub(super) struct ObservedReclaimSpan {
    copies: SelectorBytes,
    pub state: super::IngestReclaimSpan,
}

impl ObservedReclaimSpan {
    pub(super) fn recheck(&self, file: &File, path: &Path) -> Result<()> {
        if read_span_copies(file, path)? != self.copies {
            return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
        }
        Ok(())
    }
}

/// Observe a marked inventory without constructing an Active or a repair
/// plan. A valid older copy must be the descriptor's direct predecessor;
/// a short or failed read never supplies a missing mate.
pub(super) fn observe_reclaim_span(
    file: &File,
    path: &Path,
    id: BlockStoreIdentity,
    limit: u64,
) -> Result<(ObservedReclaimSpan, Checkpoint)> {
    use super::IngestReclaimSpan;

    let copies = read_span_copies(file, path)?;
    let decoded = copies.each_ref().map(|bytes| Selector::decode(bytes, id));
    let (selection, predecessor) = select_pair(decoded).map_err(invalid)?
        .ok_or_else(|| invalid("ingest reclaim requires a valid raw span selector"))?;
    let read = RawPositionedIo::SingleAttempt;
    let mut chain = Chain::new(id, selection, predecessor, limit);
    let offset = chain.descriptor_offset().map_err(invalid)?
        .ok_or_else(|| invalid("ingest reclaim requires a marked checkpoint"))?;
    let mut bytes = [0; DESCRIPTOR_LEN];
    read.read_at(file, &mut bytes, offset)
        .map_err(|source| io_error("read raw span descriptor", path, source))?;
    let Step::Inventory { start, end, metadata_end, len, digest, .. } =
        chain.step_reclaim(&bytes).map_err(invalid)?
    else {
        return Err(invalid("ingest reclaim requires a marked checkpoint"));
    };
    let payload = read_checkpoint_payload(file, path, read, offset, len, digest)?;
    let metadata = offset..metadata_end;
    let window = start..end;
    if super::raw_inventory::decode_hold(&payload, metadata.clone(), window.clone(), limit)?.is_some() {
        return Err(invalid("marked ingest reclaim cannot hold a workspace"));
    }
    let state = match predecessor {
        Some(parent) => IngestReclaimSpan::PredecessorMate { descriptor_offset: parent.tip.offset },
        None if decoded[0] == decoded[1] => IngestReclaimSpan::Settled,
        None => IngestReclaimSpan::InvalidMate,
    };
    Ok((ObservedReclaimSpan { copies, state }, Checkpoint { device_end: limit, metadata, window, hold: None, payload, deltas: Vec::new() }))
}

fn read_checkpoint_payload(
    file: &File,
    path: &Path,
    read: RawPositionedIo,
    offset: u64,
    len: usize,
    digest: [u8; 32],
) -> Result<Vec<u8>> {
    let mut payload = vec![0; len];
    read.read_at(file, &mut payload, offset + ALIGN)
        .map_err(|source| io_error("read selected raw checkpoint", path, source))?;
    if blake3::hash(&payload).as_bytes() != &digest {
        return Err(invalid("selected raw checkpoint digest differs"));
    }
    Ok(payload)
}

fn decode_detached_delta(
    inventory: &super::raw_inventory_wire::Inventory<'_>, limit: u64,
    metadata: Range<u64>, window: Range<u64>,
) -> Result<(u64, [Option<super::raw_inventory_wire::Row>; super::raw_span_wire::MAX_DELTA_ROWS])> {
    let root = crate::pool::Pool::canonical_root_key().as_bytes32();
    let receipt = crate::pool::canonical_root_receipt_key().as_bytes32();
    let overhead = crate::record_wire::record_overhead_for_format(crate::RECORD_FORMAT_VERSION);
    // The full base's exclusive birth ceiling is checked when applying the
    // decoded rows; every individual range is already bounded here.
    inventory.delta_rows(limit, metadata, window, root, receipt, overhead,
        crate::pool_keys_wire::placement_receipt_key).map_err(invalid)
}

fn credit_delta_recovery(previous: u64, charge: u64) -> Result<u64> {
    previous.checked_add(charge)
        .filter(|&bytes| bytes <= super::raw_span_wire::MAX_DELTA_RECOVERY_BYTES)
        .ok_or_else(|| invalid("detached inventory exceeds selected recovery budget"))
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Active {
    id: BlockStoreIdentity,
    selection: Selector,
    pub start: u64,
    pub end: u64,
    checkpoint_metadata_end: Option<u64>,
    checkpoint_offset: u64,
    checkpoint_epoch: u64,
    // Every delta occupies a descriptor sector plus one row sector. Keep
    // only its offset, in physical order, in the live copyable span.
    delta_offsets: [u64; MAX_DELTAS],
    delta_count: usize,
    delta_recovery_bytes: u64,
    held_checkpoint_parent: Option<[u8; 32]>,
    hold: Option<(u64, u64)>,
    repair_copy: Option<u64>,
    repair_observed: Option<[u8; SELECTOR_LEN]>,
}

#[derive(Clone, Copy)]
enum OpenSelection {
    Recover,
    Expected(Active),
    SettledCheckpoint,
}

impl Active {
    pub(super) fn initialize(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<()> {
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            file.write_all_at(&Selector::GENESIS.encode(id), offset)
                .map_err(|source| io_error("initialize raw span selector", path, source))?;
        }
        Ok(())
    }

    pub(super) fn recover_settled_checkpoint(
        file: &File,
        path: &Path,
        id: BlockStoreIdentity,
        limit: u64,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        Self::recover_with_selection(file, path, id, limit, OpenSelection::SettledCheckpoint)
    }

    pub(super) fn recover(
        file: &File,
        path: &Path,
        id: BlockStoreIdentity,
        limit: u64,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        Self::recover_with_selection(file, path, id, limit, OpenSelection::Recover)
    }

    pub(super) fn verify_checkpoint_predecessor(
        self,
        file: &File,
        path: &Path,
        limit: u64,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        Self::recover_with_selection(file, path, self.id, limit, OpenSelection::Expected(self))
    }

    fn recover_with_selection(
        file: &File,
        path: &Path,
        id: BlockStoreIdentity,
        limit: u64,
        policy: OpenSelection,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        let expected = match policy {
            OpenSelection::Expected(span) => Some(span),
            _ => None,
        };
        let settled = matches!(policy, OpenSelection::SettledCheckpoint);
        let read = match policy {
            OpenSelection::Recover => RawPositionedIo::Recovery,
            _ => RawPositionedIo::SingleAttempt,
        };
        let mut copies = [None; 2];
        let mut read_error = None;
        let mut images = [None; 2];
        let mut selection_differs = false;
        for (i, offset) in [SELECTOR, SELECTOR + ALIGN].into_iter().enumerate() {
            let mut bytes = [0; SELECTOR_LEN];
            match read.read_at(file, &mut bytes, offset) {
                Ok(()) => {
                    images[i] = Some(bytes);
                    copies[i] = Selector::decode(&bytes, id);
                    selection_differs |= expected.is_some_and(|span| copies[i] != Some(span.selection));
                }
                Err(source) => {
                    read_error.get_or_insert(source);
                }
            }
        }
        // A complete nonmatching copy fences the live owner even if the
        // other read failed. An I/O error alone gives no such evidence.
        if selection_differs {
            return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
        }
        if expected.is_some() || settled {
            if let Some(source) = read_error {
                return Err(io_error("read raw span selector", path, source));
            }
        }
        // Check before following either pointer. A guarded inspection may
        // not adopt a newer selector or authorize repair from one copy.
        if settled && (copies[0].is_none() || copies[0] != copies[1]) {
            return Err(invalid("guarded inspection requires settled raw span selectors"));
        }
        let (selection, predecessor) = select_pair(copies).map_err(invalid)?.ok_or_else(|| {
            match read_error {
                Some(source) => io_error("read raw span selector", path, source),
                None => invalid("no valid raw span selector"),
            }
        })?;
        let mut active_start = DATA_START;
        let mut ranges = Vec::new();
        let mut chain = Chain::new(id, selection, predecessor, limit);
        let mut checkpoint = None;
        let mut checkpoint_metadata_end = None;
        let mut checkpoint_offset = 0;
        let mut checkpoint_epoch = 0;
        let mut deltas = Vec::new();
        let mut delta_offsets = [0; MAX_DELTAS];
        let mut delta_count = 0;
        let mut delta_recovery_bytes = 0u64;
        let mut held_checkpoint_parent = None;
        let mut hold = None;
        let mut active_end = limit;
        while let Some(offset) = chain.descriptor_offset().map_err(invalid)? {
            let mut bytes = [0; DESCRIPTOR_LEN];
            read.read_at(file, &mut bytes, offset)
                .map_err(|source| io_error("read raw span descriptor", path, source))?;
            match chain.step(&bytes).map_err(invalid)? {
                Step::Sealed { start, end, next } => {
                    if settled {
                        return Err(invalid("guarded inspection does not follow serial spans"));
                    }
                    if ranges.is_empty() {
                        active_start = next;
                    }
                    ranges.push(start..end);
                }
                Step::Delta { start, end, metadata_end, len, digest } => {
                    let metadata = offset..metadata_end;
                    let payload = read_checkpoint_payload(file, path, read, offset, len, digest)?;
                    let inventory = super::raw_inventory_wire::Inventory::decode(&payload).map_err(invalid)?;
                    let (charge, rows) = decode_detached_delta(&inventory, limit, metadata.clone(), start..end)?;
                    delta_recovery_bytes = credit_delta_recovery(delta_recovery_bytes, charge)?;
                    delta_offsets[delta_count] = offset;
                    delta_count += 1;
                    deltas.push(Delta {
                        occupied: metadata.end - charge..metadata.end,
                        ceiling: inventory.next,
                        rows,
                    });
                }
                Step::Inventory { start, end, metadata_end, len, digest, epoch } => {
                    let payload = read_checkpoint_payload(file, path, read, offset, len, digest)?;
                    hold = super::raw_inventory::decode_hold(&payload, offset..metadata_end, start..end, limit)?;
                    if (hold.is_some() && delta_count != 0)
                        || deltas.iter().any(|delta| offset < delta.occupied.end && delta.occupied.start < metadata_end)
                    {
                        return Err(invalid("detached inventory overlaps base metadata or workspace"));
                    }
                    if hold.is_some() && selection.generation > 2 {
                        let parent = Selector { generation: selection.generation - 1, tip: descriptor_parent(&bytes) };
                        held_checkpoint_parent = selector_seal(parent, id);
                    }
                    deltas.sort_unstable_by_key(|delta| delta.occupied.start);
                    if deltas.windows(2).any(|p| p[0].occupied.end > p[1].occupied.start) {
                        return Err(invalid("overlapping detached inventories"));
                    }
                    delta_offsets[..delta_count].sort_unstable();
                    active_start = start;
                    active_end = end;
                    checkpoint_metadata_end = Some(metadata_end);
                    checkpoint_offset = offset;
                    checkpoint_epoch = epoch;
                    checkpoint = Some(Checkpoint {
                        device_end: limit,
                        metadata: offset..metadata_end,
                        window: start..end,
                        hold: hold.map(|(start, end)| start..end),
                        payload,
                        deltas: std::mem::take(&mut deltas),
                    });
                }
            }
        }
        if active_start > limit.saturating_sub(RECORD_HEADER_LEN_U64) {
            return Err(invalid("raw span selector leaves member geometry"));
        }
        // A live predecessor can still be a serial chain. Compare the
        // recovered geometry, not a checkpoint-only descriptor shape.
        if expected.is_some_and(|span| {
            span.start != active_start
                || span.end != active_end
                || span.checkpoint_metadata_end != checkpoint_metadata_end
                || span.checkpoint_offset != checkpoint_offset
                || span.checkpoint_epoch != checkpoint_epoch
                || span.delta_count != delta_count
                || span.delta_offsets[..delta_count] != delta_offsets[..delta_count]
                || span.delta_recovery_bytes != delta_recovery_bytes
        }) {
            return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
        }
        ranges.reverse();
        let mate = copies.iter().position(|copy| *copy != Some(selection));
        Ok((
            Self {
                id,
                selection,
                start: active_start,
                end: active_end,
                checkpoint_metadata_end,
                checkpoint_offset,
                checkpoint_epoch,
                delta_offsets,
                delta_count,
                delta_recovery_bytes,
                held_checkpoint_parent,
                hold,
                repair_copy: mate.map(|index| SELECTOR + index as u64 * ALIGN),
                repair_observed: mate.and_then(|index| images[index]),
            },
            ranges,
            checkpoint,
        ))
    }

    pub(super) fn selector(self) -> Selector {
        self.selection
    }

    pub(super) fn identity(self) -> BlockStoreIdentity {
        self.id
    }

    #[cfg(test)]
    pub(super) fn selector_bytes(self) -> [u8; SELECTOR_LEN] {
        self.selection.encode(self.id)
    }

    pub(super) fn needs_repair(self) -> bool {
        self.repair_copy.is_some()
    }

    pub(super) fn held_workspace(self) -> Option<Range<u64>> {
        self.hold.map(|(start, end)| start..end)
    }

    pub(super) fn checkpoint_identity(self) -> Option<[u8; 32]> {
        self.checkpoint_metadata_end?;
        // The seal binds the generation and exact descriptor pointer to
        // this member. The descriptor in turn authenticates the inventory.
        selector_seal(self.selection, self.id)
    }

    pub(super) fn held_checkpoint_parent(self) -> Option<[u8; 32]> {
        self.held_checkpoint_parent
    }

    pub(super) fn matches_checkpoint_geometry(self, metadata: &Range<u64>, window: &Range<u64>) -> bool {
        self.delta_count == 0 && self.checkpoint_offset == metadata.start && self.checkpoint_metadata_end == Some(metadata.end)
            && self.start == window.start && self.end == window.end
    }

    pub(super) fn excludes_checkpoint_range(self, range: &Range<u64>, limit: u64) -> bool {
        self.checkpoint_metadata_end.is_some()
            && !self.needs_repair() && valid_window(range.start, range.end, limit)
            && (range.end <= self.start || self.end <= range.start)
            && self.checkpoint_metadata_end.is_some_and(|end| {
                range.end <= self.checkpoint_offset || end <= range.start
            })
            && {
                let offsets = &self.delta_offsets[..self.delta_count];
                let n = offsets.partition_point(|&offset| offset + 2 * ALIGN <= range.start);
                offsets.get(n).is_none_or(|&offset| range.end <= offset)
            }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn verify_hosted_window(self, file: &File, path: &Path,
        receipt: super::raw_receipt_selection::Selection,
    ) -> Result<()> {
        self.verify_settled_selectors(file, path)?;
        receipt.verify_checkpoint_predecessor(file, path)?;
        verify_stop(file, path, self.start)
    }

    // The owner already verified and loaded the descriptor and inventory.
    // Do not follow a changed selector or reread the entire inventory here.
    pub(super) fn verify_settled_selectors(self, file: &File, path: &Path) -> Result<()> {
        let expected = self.selection.encode(self.id);
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            let mut observed = [0; SELECTOR_LEN];
            RawPositionedIo::SingleAttempt.read_at(file, &mut observed, offset)
                .map_err(|source| io_error("read raw span selector", path, source))?;
            if observed != expected {
                return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
            }
        }
        Ok(())
    }

    pub(super) fn repair_if_needed(&mut self, file: &File, path: &Path) -> Result<()> {
        if let Some(offset) = self.repair_copy {
            // Cold recovery authorizes reconstructing this mate from the
            // observed survivor. Do not retain that authority across a later
            // media change: the repair would otherwise manufacture the only
            // authenticated selector from memory.
            let survivor = SELECTOR + ((offset - SELECTOR) ^ ALIGN);
            let expected = self.selection.encode(self.id);
            let mut observed = [0; SELECTOR_LEN];
            RawPositionedIo::SingleAttempt
                .read_at(file, &mut observed, survivor)
                .map_err(|source| io_error("read raw span repair survivor", path, source))?;
            if observed != expected {
                return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
            }
            RawPositionedIo::SingleAttempt
                .read_at(file, &mut observed, offset)
                .map_err(|source| io_error("read raw span repair mate", path, source))?;
            if self.repair_observed != Some(observed) {
                return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
            }
            write_selector(file, path, self.selection, self.id, offset, RawPositionedIo::Recovery)?;
            // The repair sync can expose loss of the original witness.
            // Do not admit appends until both copies verify after that sync.
            verify_written_selector(file, path, survivor, &expected, RawPositionedIo::SingleAttempt)?;
            self.repair_copy = None;
            self.repair_observed = None;
        }
        Ok(())
    }

    pub(super) fn epoch(self) -> u64 {
        self.checkpoint_epoch
    }

    pub(super) fn has_empty_checkpoint(self, cursor: u64) -> bool {
        self.checkpoint_metadata_end.is_some() && self.start == cursor
    }

    /// Keep a coalesced append below the first offset at which an ordinary
    /// earlier barrier might seal this span. At a selected checkpoint the
    /// existing window already bounds replay, so there is no such crossing.
    pub(super) fn stays_in_append_span(self, end: u64) -> bool {
        self.repair_copy.is_none()
            && (self.checkpoint_metadata_end.is_some()
                || end.saturating_sub(self.start) < TARGET)
    }

    pub(super) fn strict_barrier_has_work(self, cursor: u64) -> bool {
        self.repair_copy.is_some() || !matches!(self.prepare_seal(cursor), Ok(None))
    }

    pub(super) fn serial_seal_gap_bound(self) -> u64 {
        if self.checkpoint_metadata_end.is_some() {
            0
        } else {
            MAX_SEAL_GAP
        }
    }

    pub(super) fn serial_seal_reserve(self, phases: u64, successor_barriers: u64) -> Option<u64> {
        // Inventory has a different replay epoch. This exception is only
        // for the virgin serial chain and must not hide a selector repair.
        (self.repair_copy.is_none() && self.checkpoint_metadata_end.is_none())
            .then_some(())?;
        self.selection.generation.checked_add(phases)?.checked_add(successor_barriers)?;
        MAX_SEAL_GAP.checked_mul(phases)
    }

    pub(super) fn prepare_seal(self, cursor: u64) -> Result<Option<Transition>> {
        if self.serial_seal_gap_bound() == 0 {
            // The selected checkpoint already bounds replay to this window.
            return Ok(None);
        }
        let Some((descriptor, start)) = successor(self.start, cursor, self.end) else {
            return Ok(None);
        };
        self.transition(descriptor, self.start..cursor, start..self.end, Vec::new(), self.end)
            .map(Some)
    }

    fn checkpoint_staging_exclusions(&self, cursor: u64) -> Result<impl Iterator<Item = Range<u64>> + '_> {
        let stop = cursor.checked_add(RECORD_HEADER_LEN_U64)
            .filter(|&stop| self.start <= cursor && stop <= self.end)
            .ok_or_else(|| invalid("raw predecessor has no valid stop header address"))?;
        let start = if self.checkpoint_metadata_end.is_some() { self.start } else { DATA_START };
        Ok(self.metadata_ranges().chain(std::iter::once(start..stop)).chain(self.held_workspace()))
    }

    pub(super) fn checkpoint_staging_gaps(
        self,
        cursor: u64,
        limit: u64,
        mut held: Vec<Range<u64>>,
    ) -> Result<Vec<Range<u64>>> {
        held.extend(self.checkpoint_staging_exclusions(cursor)?);
        Ok(free_gaps(limit, held))
    }

    #[cfg(test)]
    pub(super) fn checkpoint_metadata_start(staging: &Range<u64>, payload_len: u64) -> Option<u64> {
        staging
            .end
            .checked_sub(Self::checkpoint_metadata_bytes(payload_len)?)
            .filter(|&start| start >= staging.start)
    }

    pub(super) fn checkpoint_metadata_bytes(payload_len: u64) -> Option<u64> {
        inventory_end(0, payload_len)
    }

    fn metadata_ranges(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        self.checkpoint_metadata_end.map(|end| self.checkpoint_offset..end).into_iter()
            .chain(self.delta_offsets[..self.delta_count].iter().map(|&start| start..start + 2 * ALIGN))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn delta_count(&self) -> usize {
        self.delta_count
    }

    #[cfg(target_os = "linux")]
    pub(super) fn delta_recovery_bytes(&self) -> u64 {
        self.delta_recovery_bytes
    }

    #[cfg(target_os = "linux")]
    pub(super) fn delta_transition(self, at: u64, payload: Vec<u8>, limit: u64) -> Result<Transition> {
        let end = inventory_end(at, payload.len() as u64).ok_or_else(|| invalid("raw delta metadata overflow"))?;
        if self.delta_count >= MAX_DELTAS || self.checkpoint_epoch == 0 || self.hold.is_some()
            || !self.excludes_checkpoint_range(&(at..end), limit)
        {
            return Err(invalid("raw delta metadata is not outside the active span"));
        }
        let (selection, bytes) = self.selection.following_delta(self.id, at, self.start, self.end, &payload)
            .ok_or_else(|| invalid("invalid detached inventory delta or exhausted selection generation"))?;
        let inventory = super::raw_inventory_wire::Inventory::decode(&payload).map_err(invalid)?;
        let (charge, _) = decode_detached_delta(&inventory, limit, at..end, self.start..self.end)?;
        let mut next = self;
        next.selection = selection;
        let insert = next.delta_offsets[..next.delta_count].partition_point(|&offset| offset < at);
        next.delta_offsets.copy_within(insert..next.delta_count, insert + 1);
        next.delta_offsets[insert] = at;
        next.delta_count += 1;
        next.delta_recovery_bytes = credit_delta_recovery(self.delta_recovery_bytes, charge)?;
        Ok(Transition { predecessor: self.selection, next, bytes, payload, keeps_append: true })
    }

    /// Unlike staging for a new immutable base, a live detached grant
    /// must leave room for every possible append, not just the old stop.
    #[cfg(target_os = "linux")]
    pub(super) fn mask_detached(self, space: &mut super::raw_space::Space) -> bool {
        if self.checkpoint_epoch == 0 || self.checkpoint_metadata_end.is_none() || self.needs_repair() {
            return false;
        }
        space.exclude_bytes(self.start..self.end);
        for range in self.metadata_ranges().chain(self.held_workspace()) { space.exclude_bytes(range); }
        true
    }

    /// Exclude predecessor-only geometry without walking the selected
    /// history again. Only the durable successor can reuse these intervals.
    #[cfg(target_os = "linux")]
    pub(super) fn mask_retaining_staging(self, cursor: u64, space: &mut super::raw_space::Space) -> Result<()> {
        for range in self.checkpoint_staging_exclusions(cursor)? { space.exclude_bytes(range); }
        Ok(())
    }

    #[cfg(any(not(target_os = "linux"), test, feature = "ingest-test-fixture"))]
    pub(super) fn plan_direct_checkpoint(
        limit: u64,
        payload_len: u64,
        staging: &[Range<u64>],
        retained: Vec<Range<u64>>,
    ) -> Option<(u64, Range<u64>)> {
        let metadata = Self::checkpoint_metadata_bytes(payload_len)?;
        direct_checkpoint_placement(staging.iter().cloned(), &free_gaps(limit, retained), metadata)
    }

    #[cfg(any(test, not(target_os = "linux")))]
    pub(super) fn checkpoint_window(
        limit: u64,
        payload_len: u64,
        descriptor: u64,
        retained: Vec<Range<u64>>,
    ) -> Option<Range<u64>> {
        Self::choose_checkpoint_window(limit, payload_len, descriptor, retained, None)
    }

    #[cfg(any(test, not(target_os = "linux")))]
    pub(super) fn choose_checkpoint_window(
        limit: u64, payload_len: u64, descriptor: u64, mut retained: Vec<Range<u64>>,
        requested: Option<Range<u64>>,
    ) -> Option<Range<u64>> {
        // The window is named, not used before both selectors verify. A
        // planned anchor must still avoid all retained records and metadata.
        retained.push(descriptor..inventory_end(descriptor, payload_len)?);
        let gaps = free_gaps(limit, retained);
        if let Some(window) = requested {
            return (valid_window(window.start, window.end, limit)
                && gaps.iter().any(|gap| gap.start <= window.start && window.end <= gap.end)).then_some(window);
        }
        largest_gap(&gaps)
    }

    pub(super) fn checkpoint_transition(
        self,
        descriptor: u64,
        window: Range<u64>,
        mut payload: Vec<u8>,
        limit: u64,
    ) -> Result<Transition> {
        if let Some(hold) = self.held_workspace() {
            super::raw_inventory::append_hold(&mut payload, hold)?;
        }
        self.transition(descriptor, window.clone(), window, payload, limit)
    }

    #[cfg(test)]
    pub(super) fn prepare_checkpoint(
        self,
        limit: u64,
        payload: Vec<u8>,
        descriptor: u64,
        retained: Vec<Range<u64>>,
    ) -> Result<Option<Transition>> {
        Self::checkpoint_window(limit, payload.len() as u64, descriptor, retained)
            .map(|window| self.checkpoint_transition(descriptor, window, payload, limit))
            .transpose()
    }

    fn transition(
        self,
        offset: u64,
        range: Range<u64>,
        window: Range<u64>,
        payload: Vec<u8>,
        limit: u64,
    ) -> Result<Transition> {
        let checkpoint_metadata_end = if payload.is_empty() {
            None
        } else {
            Some(
                inventory_end(offset, payload.len() as u64)
                    .ok_or_else(|| invalid("raw checkpoint metadata end overflows"))?,
            )
        };
        let hold = if let Some(end) = checkpoint_metadata_end {
            super::raw_inventory::decode_hold(&payload, offset..end, window.clone(), limit)?
        } else {
            None
        };
        if self.hold.is_some() && self.hold != hold {
            return Err(invalid("raw checkpoint changed its held workspace"));
        }
        let (selection, bytes) = self
            .selection
            .following_descriptor(self.id, offset, range.start, range.end, &payload)
            .ok_or_else(|| invalid("raw span generation exhausted"))?;
        Ok(Transition {
            predecessor: self.selection,
            next: Self {
                id: self.id,
                selection,
                start: window.start,
                end: window.end,
                checkpoint_metadata_end,
                checkpoint_offset: if checkpoint_metadata_end.is_some() { offset } else { 0 },
                checkpoint_epoch: if checkpoint_metadata_end.is_some() { selection.generation } else { 0 },
                delta_offsets: [0; MAX_DELTAS],
                delta_count: 0,
                delta_recovery_bytes: 0,
                held_checkpoint_parent: hold.and_then(|_| selector_seal(self.selection, self.id)),
                hold,
                repair_copy: None,
                repair_observed: None,
            },
            payload,
            bytes,
            keeps_append: false,
        })
    }
}

fn free_gaps(limit: u64, mut held: Vec<Range<u64>>) -> Vec<Range<u64>> {
    let mut gaps = Vec::new();
    let mut cursor = DATA_START;
    held.sort_unstable_by_key(|range| range.start);
    for next in held.into_iter().chain([limit..limit]) {
        let Some(start) = cursor.checked_next_multiple_of(ALIGN) else {
            break;
        };
        let end = next.start.min(limit) / ALIGN * ALIGN;
        if valid_window(start, end, limit) {
            gaps.push(start..end);
        }
        cursor = cursor.max(next.end);
    }
    gaps
}

pub(super) fn largest_gap(gaps: &[Range<u64>]) -> Option<Range<u64>> {
    gaps.iter()
        .max_by_key(|gap| window_score(gap))
        .cloned()
}

fn window_score(range: &Range<u64>) -> (u64, std::cmp::Reverse<u64>) {
    (range.end - range.start, std::cmp::Reverse(range.start))
}

// Both lists are sorted, disjoint, sector-aligned gaps. A strict
// intersection therefore always contains at least one full sector.
#[cfg(test)]
fn shared_gaps<'a>(mut left: &'a [Range<u64>], mut right: &'a [Range<u64>])
    -> impl Iterator<Item = Range<u64>> + 'a
{
    std::iter::from_fn(move || loop {
        let (a, b) = (left.first()?, right.first()?);
        let start = a.start.max(b.start);
        let end = a.end.min(b.end);
        if a.end == end { left = &left[1..]; }
        if b.end == end { right = &right[1..]; }
        if start < end { return Some(start..end); }
    })
}

/// The staging gaps exclude the predecessor; the successor gaps exclude
/// only retained records. Both lists are sorted and sector aligned. Place
/// metadata at either edge of a staging gap: an interior position cannot
/// leave a larger contiguous window. Only the occupied gap is split.
#[cfg(any(not(target_os = "linux"), test, feature = "ingest-test-fixture"))]
fn direct_checkpoint_placement(
    staging: impl Iterator<Item = Range<u64>>,
    successor: &[Range<u64>],
    metadata: u64,
) -> Option<(u64, Range<u64>)> {
    let mut widest = &(0..0);
    let mut other = widest;
    for gap in successor {
        if window_score(gap) > window_score(widest) {
            other = widest;
            widest = gap;
        } else if window_score(gap) > window_score(other) {
            other = gap;
        }
    }
    let mut gaps = successor.iter().peekable();
    let mut best: Option<(u64, Range<u64>)> = None;
    for stage in staging {
        let Some(right) = stage.end.checked_sub(metadata).filter(|&off| off >= stage.start) else {
            continue;
        };
        while gaps.peek().is_some_and(|gap| gap.end <= stage.start) {
            gaps.next();
        }
        let gap = *gaps.peek()?;
        if gap.start > stage.start || stage.end > gap.end {
            return None;
        }
        let untouched = if gap == widest { other } else { widest };
        for offset in [stage.start, right] {
            let window = [gap.start..offset, offset + metadata..gap.end, untouched.clone()]
                .into_iter()
                .max_by_key(window_score)
                .expect("three candidate windows");
            if window.end - window.start >= ALIGN
                && best.as_ref().is_none_or(|(previous, range)| {
                    (window_score(&window), offset) > (window_score(range), *previous)
                })
            {
                best = Some((offset, window));
            }
        }
    }
    best
}

/// The widest aligned window that intersects at most the allowed copy
/// bytes. The reserved pack and exact held addresses split the search.
fn relocation_window(
    limit: u64,
    pack: &Range<u64>,
    ordered: &[(Range<u64>, bool)],
    budget: u64,
) -> Option<(Range<u64>, u64)> {
    let mut left = 0;
    let mut start = DATA_START;
    let mut copied = 0;
    let mut best: Option<(Range<u64>, u64)> = None;
    let barrier = [(pack.clone(), false)];
    let at = ordered.partition_point(|(range, _)| range.start < pack.start);
    debug_assert!(at == 0 || ordered[at - 1].0.end <= pack.start);
    debug_assert!(at == ordered.len() || pack.end <= ordered[at].0.start);
    for (right, (range, movable)) in ordered[..at]
        .iter()
        .chain(&barrier)
        .chain(&ordered[at..])
        .enumerate()
    {
        let end = range.start / ALIGN * ALIGN;
        if valid_window(start, end, limit)
            && best.as_ref().is_none_or(|(window, bytes)| {
                (end - start, std::cmp::Reverse(copied))
                    > (window.end - window.start, std::cmp::Reverse(*bytes))
            })
        {
            best = Some((start..end, copied));
        }
        if !movable {
            left = right + 1;
            start = range.end.checked_next_multiple_of(ALIGN)?;
            copied = 0;
            continue;
        }
        copied += range.end - range.start;
        while copied > budget {
            let (removed, _) = &ordered[left - usize::from(left > at)];
            start = removed.end.checked_next_multiple_of(ALIGN)?;
            copied -= removed.end - removed.start;
            left += 1;
        }
    }
    best
}

pub(super) enum CopyPlacement {
    Packed { cursor: u64 },
    Scattered(std::collections::BTreeMap<u64, u64>),
}

impl CopyPlacement {
    pub(super) fn take(&mut self, source: u64, length: u64, descriptor: u64) -> Option<u64> {
        match self {
            Self::Packed { cursor } => {
                let start = *cursor;
                *cursor = start.checked_add(length).filter(|end| *end <= descriptor)?;
                Some(start)
            }
            Self::Scattered(placed) => placed.remove(&source),
        }
    }
}

pub(super) struct RelocationPlan {
    pub window: Range<u64>,
    pub copies: CopyPlacement,
    pub descriptor: u64,
}

/// Try at most four predecessor-free gaps and two packing directions per
/// budget. The plan copies a whole target's occupants or copies nothing.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_relocation(
    limit: u64,
    staging: &[Range<u64>],
    mut retained: Vec<(Range<u64>, bool)>,
    metadata: u64,
    previous: u64,
    direct: u64,
    empty: bool,
    pressure_floor: Option<u64>,
    for_grant: bool,
) -> Option<RelocationPlan> {
    let movable = retained
        .iter()
        .filter(|(_, movable)| *movable)
        .try_fold(0_u64, |sum, (r, _)| sum.checked_add(r.end - r.start))?
        .checked_next_multiple_of(ALIGN)?;
    // Once the last writes are gone, finish a bounded repack even when the
    // immediate gain is smaller than the copy cost. In this case the window
    // must strictly grow, and an entire surviving movable set costs at most
    // TARGET. Do not waive that cost for a substantially retained member.
    if pressure_floor.is_none() && !empty && movable <= TARGET && direct >= previous {
        // Publish the retirement first. A later pass may repack survivors
        // without spending today's staging on records about to be retired.
        return None;
    }
    let finish_empty_repack = empty && movable <= TARGET;
    let mut budgets = [
        0,
        256 * 1024,
        1024 * 1024,
        2 * 1024 * 1024,
        4 * 1024 * 1024,
        TARGET,
        movable.min(TARGET),
    ];
    budgets.sort_unstable();
    retained.sort_unstable_by_key(|(range, _)| range.start);
    retained.push((limit..limit, false));
    let mut staging = staging.to_vec();
    staging.sort_unstable_by_key(|range| std::cmp::Reverse(range.end - range.start));
    let mut best = None;
    let mut score = direct.max(previous);
    let mut pressure = None;
    for stage in staging.iter().take(4) {
        let Some(copy_ceiling) = (stage.end - stage.start).checked_sub(metadata) else {
            continue;
        };
        for (index, preset) in budgets.into_iter().enumerate() {
            let budget = preset.min(copy_ceiling);
            if index > 0 && budget == budgets[index - 1] {
                continue;
            }
            let pack_len = metadata + budget;
            for start in [stage.start, stage.end - pack_len] {
                let pack = start..start + pack_len;
                let Some((target, bytes)) = relocation_window(limit, &pack, &retained, budget)
                else {
                    continue;
                };
                let window = target.end - target.start;
                // Prefer voluntary retention over copying unless the extra
                // writable space earns the I/O; don't trade one for one.
                let net = if finish_empty_repack {
                    window
                } else {
                    window.saturating_sub(2 * bytes)
                };
                let plan = || RelocationPlan {
                    window: target.clone(),
                    copies: CopyPlacement::Packed { cursor: start },
                    descriptor: start + budget,
                };
                if net > score {
                    score = net;
                    best = Some(plan());
                }
                if pressure_floor.is_some_and(|floor| window >= floor) {
                    // A blocked grant needs durable progress, not the cheapest
                    // first activation. Prefer headroom for the following write.
                    let cheaper = u64::MAX - bytes;
                    let rank = if for_grant { (window, cheaper) } else { (cheaper, window) };
                    if pressure.as_ref().is_none_or(|(current, _)| rank > *current) {
                        pressure = Some((rank, plan()));
                    }
                }
            }
            // Try the exact remaining capacity once rather than stopping at
            // the last preset that fit in this staging gap.
            if budget == copy_ceiling {
                break;
            }
        }
    }
    // Keep an ordinary relocation if it already restores the same floor.
    // Otherwise activation may pay the existing bounded copy budget once.
    if let Some((_, plan)) = pressure {
        if for_grant || best.as_ref().is_none_or(|best| {
            pressure_floor.is_some_and(|floor| best.window.end - best.window.start < floor)
        }) {
            return Some(plan);
        }
    }
    if let Some(floor) = pressure_floor {
        if best.as_ref().is_none_or(|plan| plan.window.end - plan.window.start < floor) {
            // Reuse the same bounded whole-record placement when a useful
            // window needs copies in separate predecessor-free intervals.
            return scattered_checkpoint_window(&staging, &retained, metadata, limit,
                floor.max(previous.checked_add(1)?)).or(best);
        }
    }
    best
}

/// Last resort for an exact, blocked discard with authenticated omissions.
pub(super) fn plan_contiguous_discard_rescue(
    limit: u64, staging: &[Range<u64>], mut retained: Vec<(Range<u64>, bool)>, metadata: u64, width: u64,
) -> Option<RelocationPlan> {
    let stage = largest_gap(staging)?;
    let ceiling = (stage.end - stage.start).checked_sub(metadata)?.min(2 * TARGET);
    if ceiling <= TARGET { return None; }
    retained.sort_unstable_by_key(|(range, _)| range.start);
    retained.push((limit..limit, false));
    let mut best = None;
    for budget in [ceiling, ceiling.saturating_sub(ALIGN)] {
        let pack = stage.end - (metadata + budget)..stage.end;
        let Some((window, copied)) = relocation_window(limit, &pack, &retained, budget) else { continue; };
        if window.end - window.start < width { continue; }
        if best.as_ref().is_none_or(|(old, _)| copied < *old) {
            best = Some((copied, RelocationPlan {
                window, descriptor: stage.end - metadata, copies: CopyPlacement::Packed { cursor: pack.start },
            }));
        }
    }
    best.map(|(_, plan)| plan)
}

/// The descriptor needs a contiguous interval; each copied record needs only
/// its own predecessor-free interval outside the proposed successor window.
fn stage_scattered_relocation(
    staging: &[Range<u64>], rows: &[(Range<u64>, bool)], metadata: u64, window: Range<u64>,
) -> Option<(usize, RelocationPlan)> {
    use std::collections::{BTreeMap, BTreeSet};
    let first = rows.partition_point(|(range, _)| range.end <= window.start);
    let mut sources = Vec::new();
    let mut bytes = 0u64;
    for (range, movable) in rows[first..].iter().take_while(|(range, _)| range.start < window.end) {
        let length = range.end - range.start;
        bytes = bytes.checked_add(length)?;
        if !movable || bytes > TARGET { return None; }
        sources.push((length, range.start));
    }
    let mut lanes = Vec::new();
    for gap in staging {
        for (start, end) in [(gap.start, gap.end.min(window.start)), (gap.start.max(window.end), gap.end)] {
            if start < end { lanes.push((end - start, start)); }
        }
    }
    if lanes.iter().map(|(len, _)| len).sum::<u64>() < metadata.checked_add(bytes)? { return None; }
    lanes.sort_unstable_by(|a, b| b.cmp(a));
    sources.sort_unstable_by(|a, b| b.cmp(a));
    let eligible = &lanes[..lanes.partition_point(|&(len, _)| len >= metadata)];
    // If the wide lanes are needed for whole frames, try consuming the
    // smallest remaining lane that can hold the descriptor and inventory.
    let fallback = eligible.get(4..).and_then(|rest| rest.last());
    for &(len, descriptor) in eligible.iter().take(4).chain(fallback) {
        let mut free: BTreeSet<_> = lanes.iter().copied().collect();
        free.remove(&(len, descriptor));
        free.insert((len - metadata, descriptor + metadata));
        // Largest records first; carve each whole record from the
        // smallest remaining interval that fits it. Never touch a pin.
        let mut placed = BTreeMap::new();
        for &(size, source) in &sources {
            let Some(slot) = free.range((size, 0)..).next().copied() else { break; };
            free.remove(&slot);
            free.insert((slot.0 - size, slot.1 + size));
            placed.insert(source, slot.1);
        }
        if placed.len() == sources.len() {
            return Some((sources.len(), RelocationPlan { window, descriptor, copies: CopyPlacement::Scattered(placed) }));
        }
    }
    None
}

/// Clear the prefix without first filling it with the copied survivors.
/// Keep only the funded minimum window here; the next selection reuses
/// this empty prefix and preserves its stop until the new tail is durable.
pub(super) fn plan_reopen_prefix(
    staging: &[Range<u64>], mut retained: Vec<(Range<u64>, bool)>, metadata: u64, limit: u64, width: u64,
) -> Option<RelocationPlan> {
    let end = DATA_START.checked_add(width.checked_next_multiple_of(ALIGN)?)?;
    if !valid_window(DATA_START, end, limit) { return None; }
    retained.sort_unstable_by_key(|(range, _)| range.start);
    stage_scattered_relocation(staging, &retained, metadata, DATA_START..end).map(|(_, plan)| plan)
}

pub(super) fn plan_reopen_tail(
    staging: &[Range<u64>], mut retained: Vec<(Range<u64>, bool)>, metadata: u64, limit: u64, width: u64,
) -> Option<RelocationPlan> {
    retained.sort_unstable_by_key(|(range, _)| range.start);
    furthest_scattered_window(staging, &retained, metadata, width, limit - DATA_START,
        |bytes| limit - bytes..limit).map(|(_, plan)| plan)
}

fn furthest_scattered_window(
    staging: &[Range<u64>], rows: &[(Range<u64>, bool)], metadata: u64, width: u64, cap: u64,
    at: impl Fn(u64) -> Range<u64>,
) -> Option<(usize, RelocationPlan)> {
    let mut lo = width.checked_next_multiple_of(ALIGN)? / ALIGN;
    let mut hi = cap / ALIGN;
    if lo > hi { return None; }
    let mut found = stage_scattered_relocation(staging, rows, metadata, at(lo * ALIGN))?;
    // Seek larger headroom with a bounded heuristic. Recheck every exact
    // candidate; a miss does not establish that no such placement exists.
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if let Some(plan) = stage_scattered_relocation(staging, rows, metadata, at(mid * ALIGN)) {
            lo = mid;
            found = plan;
        } else {
            hi = mid - 1;
        }
    }
    Some(found)
}

fn scattered_checkpoint_window(
    staging: &[Range<u64>], rows: &[(Range<u64>, bool)], metadata: u64, limit: u64, width: u64,
) -> Option<RelocationPlan> {
    let width = width.checked_next_multiple_of(ALIGN)?;
    let mut best = None;
    let mut rank = (0, std::cmp::Reverse(usize::MAX));
    // A descriptor may occupy a staging edge while the target crosses the
    // rest of that same gap. Leave its exact width at either end as well.
    let anchors = [(DATA_START, false), (limit, true)].into_iter().chain(staging.iter().take(4).flat_map(|r| {
        let fits = r.end - r.start >= metadata;
        [Some((r.start, false)), Some((r.end, true)), fits.then(|| (r.start + metadata, false)),
         fits.then(|| (r.end - metadata, true))].into_iter().flatten()
    }));
    for (anchor, right) in anchors {
        let cap = if right { anchor - DATA_START } else { limit - anchor };
        let at = |n| if right { anchor - n..anchor } else { anchor..anchor + n };
        let Some(found) = furthest_scattered_window(staging, rows, metadata, width, cap, at) else { continue; };
        let current = ((found.1.window.end - found.1.window.start) / ALIGN, std::cmp::Reverse(found.0));
        if current > rank { rank = current; best = Some(found.1); }
    }
    best
}

pub(super) struct Checkpoint {
    pub device_end: u64,
    pub metadata: Range<u64>,
    pub window: Range<u64>,
    pub hold: Option<Range<u64>>,
    pub payload: Vec<u8>,
    pub deltas: Vec<Delta>,
}

pub(super) struct Delta {
    pub occupied: Range<u64>,
    pub ceiling: u64,
    pub rows: [Option<super::raw_inventory_wire::Row>; super::raw_span_wire::MAX_DELTA_ROWS],
}

const WRITE_INVENTORY: &str = "write raw checkpoint";
const WRITE_DESCRIPTOR: &str = "write raw span descriptor";

pub(super) fn short_inventory_stage(error: &StoreError) -> bool {
    matches!(error, StoreError::Io { operation: WRITE_INVENTORY | WRITE_DESCRIPTOR, source, .. }
        if source.kind() == std::io::ErrorKind::WriteZero)
}

pub(super) struct Transition {
    predecessor: Selector,
    pub next: Active,
    bytes: [u8; DESCRIPTOR_LEN],
    payload: Vec<u8>,
    pub keeps_append: bool,
}

impl Transition {
    #[cfg(target_os = "linux")]
    pub(super) fn follows_detached(&self, active: Active) -> bool {
        self.keeps_append && self.predecessor == active.selector()
            && self.next.epoch() == active.epoch()
    }

    pub(super) fn avoids(&self, range: &Range<u64>) -> bool {
        self.next.excludes_checkpoint_range(range, u64::MAX)
    }

    pub(super) fn checkpoint_bytes(&self) -> u64 {
        self.payload.len() as u64
    }

    pub(super) fn stage(&self, file: &File, path: &Path, positioned: RawPositionedIo) -> Result<()> {
        // A selected inventory can name a write range overlapping old
        // records: only virgin serial seals may clear the successor early.
        if !self.payload.is_empty() {
            positioned.write_at(file, &self.payload, self.next.selection.tip.offset + ALIGN)
                .map_err(|source| io_error(WRITE_INVENTORY, path, source))?;
        } else {
            positioned.write_at(file, &[0; RECORD_HEADER_LEN_U64 as usize], self.next.start)
                .map_err(|source| io_error("initialize raw span successor", path, source))?;
        }
        positioned.write_at(file, &self.bytes, self.next.selection.tip.offset)
            .map_err(|source| io_error(WRITE_DESCRIPTOR, path, source))
    }

    pub(super) fn verify_prepared(&self, file: &File, path: &Path, positioned: RawPositionedIo) -> Result<()> {
        self.verify_prepared_with(file, path, positioned, |offset, bytes| {
            let mut observed = vec![0; bytes.len()];
            positioned.read_at(file, &mut observed, offset)
                .map_err(|source| io_error("verify raw checkpoint", path, source))?;
            if observed != bytes { return Err(invalid("raw checkpoint changed after sync")); }
            Ok(())
        })
    }

    pub(super) fn verify_prepared_with<E: From<StoreError>>(&self, file: &File, path: &Path, positioned: RawPositionedIo,
        compare: impl FnOnce(u64, &[u8]) -> std::result::Result<(), E>) -> std::result::Result<(), E> {
        if !self.payload.is_empty() {
            compare(self.next.selection.tip.offset + ALIGN, &self.payload)?;
        }
        if self.payload.is_empty() {
            let mut successor = [0; RECORD_HEADER_LEN_U64 as usize];
            positioned.read_at(file, &mut successor, self.next.start)
                .map_err(|source| io_error("verify raw span successor", path, source))?;
            if successor.iter().any(|byte| *byte != 0) {
                return Err(invalid("raw span successor was not empty after sync").into());
            }
        }
        Ok(self.verify_prepared_controls(file, path, positioned)?)
    }

    fn verify_prepared_controls(&self, file: &File, path: &Path, positioned: RawPositionedIo) -> Result<()> {
        let mut observed = [0; DESCRIPTOR_LEN];
        positioned.read_at(file, &mut observed, self.next.selection.tip.offset)
            .map_err(|source| io_error("verify raw span descriptor", path, source))?;
        if observed != self.bytes {
            return Err(invalid(
                "raw span descriptor failed verification after sync",
            ));
        }
        // RawCheckpointActivation.v: staging is predecessor-free, but the
        // first selecting write may overwrite the last exact old copy. A
        // live transition has no cold-recovery repair ticket, so require
        // both predecessor witnesses immediately before changing either.
        let predecessor = self.predecessor.encode(self.next.id);
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            let mut observed = [0; SELECTOR_LEN];
            RawPositionedIo::SingleAttempt
                .read_at(file, &mut observed, offset)
                .map_err(|source| io_error("read raw span transition predecessor", path, source))?;
            if observed != predecessor {
                return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn prepare_barrier(&self, receipt: super::raw_receipt_selection::Selection,
        path: &Path) -> Result<crate::host_io::Barrier>
    {
        if self.payload.is_empty() { return Err(invalid("raw body inventory has no payload")); }
        let parent = self.predecessor.encode(self.next.id);
        let receipt = receipt.hosted_predecessor();
        let [a, b, c] = super::raw_receipt_wire::OFFSETS;
        let tip = self.next.selection.tip.offset;
        crate::host_io::Barrier::new(
            &[(SELECTOR, &parent), (SELECTOR + ALIGN, &parent), (a, &receipt), (b, &receipt), (c, &receipt)],
            &[(tip + ALIGN, &self.payload), (tip, &self.bytes)],
            &[(SELECTOR, &parent), (SELECTOR + ALIGN, &parent)],
        ).map_err(|error| io_error("prepare hosted span barrier", path, error))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn choice_barrier(&self, second: bool, path: &Path) -> Result<crate::host_io::Barrier> {
        let old = self.predecessor.encode(self.next.id);
        let new = self.next.selection.encode(self.next.id);
        let first = self.choice_offset(false);
        let mate = self.choice_offset(true);
        let plan = if second {
            crate::host_io::Barrier::new(&[(first, &new), (mate, &old)], &[(mate, &new)], &[(first, &new)])
        } else {
            crate::host_io::Barrier::new(&[(first, &old), (mate, &old)], &[(first, &new)], &[])
        };
        plan.map_err(|error| io_error("prepare hosted span choice", path, error))
    }

    fn choice_offset(&self, second: bool) -> u64 {
        let first = self.next.selection.first_copy_offset();
        if second { SELECTOR + ((first - SELECTOR) ^ ALIGN) } else { first }
    }

    pub(super) fn publish(self, file: &File, path: &Path, positioned: RawPositionedIo) -> Result<Active> {
        self.verify_prepared(file, path, positioned)?;
        self.select(file, path, positioned)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn publish_hosted_base(self, file: &File, path: &Path,
        receipt: super::raw_receipt_selection::Selection,
        readback: Option<&mut super::host_repack::InventoryReadback<'_>>, current: &dyn Fn() -> bool,
    ) -> super::host_repack::InventoryResult<Active> {
        let once = RawPositionedIo::SingleAttempt;
        match readback {
            Some(returns) => self.verify_prepared_with(file, path, once,
                |offset, bytes| returns.compare(offset, bytes, current))?,
            None => self.verify_prepared(file, path, once)?,
        }
        Ok(self.select_hosted(file, path, once, receipt, || {
            if !current() { return Err(invalid("retaining refill lost its selector turn")); }
            Ok(())
        })?)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn publish_staged(self, file: &File, path: &Path, positioned: RawPositionedIo,
        receipt: super::raw_receipt_selection::Selection, still_authorized: impl FnOnce() -> Result<()>,
    ) -> Result<Active> {
        // The exclusive repack already verified the full prepared image
        // and every copy without releasing either writer or raw read gate.
        self.verify_prepared_controls(file, path, positioned)?;
        self.select_hosted(file, path, positioned, receipt, still_authorized)
    }

    // Both retaining refill and relocation transfer a complete inventory,
    // not a delta or virgin serial seal. The new stop can still belong to
    // the predecessor until both durable selector copies have changed.
    #[cfg(target_os = "linux")]
    fn select_hosted(self, file: &File, path: &Path, positioned: RawPositionedIo,
        receipt: super::raw_receipt_selection::Selection, still_authorized: impl FnOnce() -> Result<()>,
    ) -> Result<Active> {
        if self.keeps_append || !self.next.has_empty_checkpoint(self.next.start)
            || self.next.held_workspace().is_some()
        { return Err(invalid("hosted inventory needs a fresh append window")); }
        let once = RawPositionedIo::SingleAttempt;
        let mut observed = [0; super::RECORD_HEADER_LEN];
        once.read_at(file, &mut observed, self.next.start)
            .map_err(|error| io_error("observe hosted inventory stop", path, error))?;
        // A crash after the first selector already exposes this header to
        // replay. Even a damaged header of the new epoch is ambiguous.
        if crate::record_wire::observed_window_epoch(&observed) == self.next.epoch() {
            return Err(invalid("hosted inventory found a preexisting successor record"));
        }
        receipt.verify_checkpoint_predecessor(file, path)?;
        still_authorized()?;
        let next = self.select(file, path, positioned)?;
        if observed != [0; super::RECORD_HEADER_LEN] {
            once.write_at(file, &[0; super::RECORD_HEADER_LEN], next.start)
                .map_err(|error| io_error("initialize hosted inventory stop", path, error))?;
            once.sync_data(file).map_err(|error| io_error("sync hosted inventory stop", path, error))?;
        }
        next.verify_hosted_window(file, path, receipt)?;
        Ok(next)
    }

    fn select(self, file: &File, path: &Path, positioned: RawPositionedIo) -> Result<Active> {
        let first = self.choice_offset(false);
        let second = self.choice_offset(true);
        // Do not admit successor appends until both copies name it. A torn
        // first copy can leave the old choice, but once successor writes can
        // be acknowledged, losing one sector cannot select the predecessor.
        for offset in [first, second] {
            write_selector(file, path, self.next.selection, self.next.id, offset, positioned)?;
        }
        // A successful second barrier can still have lost the first copy.
        // Observe the exact pair after it, before allowing successor appends.
        verify_written_selector(file, path, first, &self.next.selection.encode(self.next.id),
                                RawPositionedIo::SingleAttempt)?;
        Ok(self.next)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn verify_stop(file: &File, path: &Path, at: u64) -> Result<()> {
    let mut bytes = [0xff; super::RECORD_HEADER_LEN];
    RawPositionedIo::SingleAttempt.read_at(file, &mut bytes, at)
        .map_err(|error| io_error("verify hosted inventory stop", path, error))?;
    if bytes != [0; super::RECORD_HEADER_LEN] { return Err(invalid(super::RAW_TAIL_TERMINATOR_CHANGED)); }
    Ok(())
}

fn write_selector(
    file: &File,
    path: &Path,
    selection: Selector,
    id: BlockStoreIdentity,
    offset: u64,
    positioned: RawPositionedIo,
) -> Result<()> {
    let bytes = selection.encode(id);
    positioned.write_at(file, &bytes, offset)
        .and_then(|()| file.sync_data())
        .map_err(|source| io_error("publish raw span selector", path, source))?;
    verify_written_selector(file, path, offset, &bytes, positioned)
}

fn verify_written_selector(
    file: &File,
    path: &Path,
    offset: u64,
    expected: &[u8; SELECTOR_LEN],
    positioned: RawPositionedIo,
) -> Result<()> {
    let mut observed = [0; SELECTOR_LEN];
    positioned.read_at(file, &mut observed, offset)
        .map_err(|source| io_error("verify raw span selector", path, source))?;
    if &observed != expected {
        return Err(invalid("raw span selector failed verification after sync"));
    }
    Ok(())
}

#[cfg(test)]
mod checkpoint_activation_tests {
    use super::*;

    #[test]
    fn selected_raw_checkpoint_refuses_a_window_in_the_reserved_prefix() {
        let scratch = tempfile::tempdir().unwrap();
        let path = match std::env::var_os("TIDEFS_TEST_CHECKPOINT_BOUNDS_MEMBER") {
            #[cfg(target_os = "linux")]
            Some(path) => {
                use std::os::unix::fs::FileTypeExt;
                let path = std::path::PathBuf::from(path);
                assert!(path.metadata().unwrap().file_type().is_block_device());
                path
            }
            _ => {
                let path = scratch.path().join("member.img");
                File::create(&path).unwrap().set_len(64 << 20).unwrap();
                path
            }
        };
        let id = super::super::block_device_open_tests::block_test_identity();
        let options = || super::super::block_device_open_tests::block_options(32 << 20);
        super::super::LocalObjectStore::initialize_block_device_bootstrap(&path, id).unwrap();
        let read_only = || super::super::LocalObjectStore::open_block_device_read_only_existing(
            &path, options(), id.pool_guid, id.device_guid,
        );
        let writable = || super::super::LocalObjectStore::open_block_device_writable_existing(
            &path, options(), id,
        );
        let mut owner = writable().unwrap();
        let key = crate::ObjectKey::from_name(b"checkpoint window lower bound");
        owner.put(key, b"retained bytes").unwrap();
        owner.sync_strict_pool_authority().unwrap();
        assert!(owner.checkpoint_raw_inventory(&[]).unwrap().0 > 0);
        let healthy = owner.raw_span.unwrap();
        assert!(healthy.start >= DATA_START);
        drop(owner);
        assert_eq!(read_only().unwrap().get(key).unwrap().as_deref(), Some(&b"retained bytes"[..]));
        let media = File::options().read(true).write(true).open(&path).unwrap();
        let at = healthy.selection.tip.offset;
        let mut descriptor = [0; DESCRIPTOR_LEN];
        media.read_exact_at(&mut descriptor, at).unwrap();
        let exact_descriptor = descriptor;
        // Keep the selected inventory and both selectors' authentication
        // intact. Only the aligned append window now enters reserved bytes.
        descriptor[16..24].copy_from_slice(&(DATA_START - ALIGN).to_le_bytes());
        descriptor[24..32].copy_from_slice(&DATA_START.to_le_bytes());
        seal(id, &mut descriptor);
        let mut selection = healthy.selection;
        selection.tip.digest.copy_from_slice(&descriptor[DESCRIPTOR_BODY_LEN..]);
        media.write_all_at(&descriptor, at).unwrap();
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            media.write_all_at(&selection.encode(id), offset).unwrap();
        }
        media.sync_data().unwrap();
        let mut prefix = vec![0; DATA_START as usize];
        media.read_exact_at(&mut prefix, 0).unwrap();
        let refusal = |result: Result<super::super::LocalObjectStore>| matches!(result,
            Err(StoreError::InvalidOptions { reason: "selected raw checkpoint window has invalid bounds" })
        );
        let readonly_refused = refusal(read_only());
        let writable_refused = refusal(writable());
        assert_eq!((readonly_refused, writable_refused), (true, true));
        let mut observed_prefix = vec![0; prefix.len()];
        media.read_exact_at(&mut observed_prefix, 0).unwrap();
        assert_eq!(observed_prefix, prefix);
        let mut observed = [0; DESCRIPTOR_LEN];
        media.read_exact_at(&mut observed, at).unwrap();
        assert_eq!(observed, descriptor);
        media.write_all_at(&exact_descriptor, at).unwrap();
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            media.write_all_at(&healthy.selection.encode(id), offset).unwrap();
        }
        media.sync_data().unwrap();
        assert_eq!(writable().unwrap().get(key).unwrap().as_deref(), Some(&b"retained bytes"[..]));
    }

    #[test]
    fn checkpoint_placement_matches_every_aligned_descriptor() {
        let at = |sector: u64| DATA_START + sector * ALIGN;
        let limit = at(6);
        let gaps = |occupied: u8| {
            free_gaps(limit, (0..6).filter(|i| occupied & (1 << i) != 0)
                .map(|i| at(i)..at(i + 1)).collect())
        };
        for predecessor in 0..64_u8 {
            let staging = gaps(predecessor);
            for retained in (0..64_u8).filter(|r| r & predecessor == *r) {
                let successor = gaps(retained);
                let other = gaps(predecessor & !retained);
                assert_eq!(shared_gaps(&other, &successor).collect::<Vec<_>>(), staging);
                for n in 1..=6 {
                    let metadata = n * ALIGN;
                    let expected = (0..=6 - n).filter_map(|i| {
                        let offset = at(i);
                        let end = offset + metadata;
                        if !staging.iter().any(|r| r.start <= offset && end <= r.end) {
                            return None;
                        }
                        let window = largest_gap(&free_gaps(limit, (0..6)
                            .filter(|i| retained & (1 << i) != 0)
                            .map(|i| at(i)..at(i + 1))
                            .chain([offset..end]).collect()))?;
                        Some(window_score(&window))
                    }).max();
                    let actual = direct_checkpoint_placement(shared_gaps(&other, &successor), &successor, metadata);
                    #[cfg(target_os = "linux")]
                    {
                        let indexed = |occupied: u8| {
                            let mut space = crate::store::raw_space::Space::free(DATA_START..limit);
                            for i in (0..6).filter(|i| occupied & (1 << i) != 0) {
                                space.take(at(i)..at(i + 1));
                            }
                            space
                        };
                        assert_eq!(indexed(retained).successor(&indexed(predecessor), metadata), actual);
                    }
                    if let Some((offset, window)) = &actual {
                        assert!(staging.iter().any(|r| r.start <= *offset && offset + metadata <= r.end));
                        assert!(successor.iter().any(|r| r.start <= window.start && window.end <= r.end));
                        assert!(window.end <= *offset || offset + metadata <= window.start);
                    }
                    assert_eq!(actual.map(|(_, window)| window_score(&window)), expected);
                }
            }
        }
    }

    #[test]
    fn grant_relocation_can_move_a_costly_bridge_but_not_a_pinned_one() {
        let mib = 1 << 20;
        let at = |i| DATA_START + i * mib;
        let stage = at(12)..at(16);
        let choose = |movable: bool, grant: bool| {
            // Two 3 MiB holes straddle one 3 MiB live bridge. The 4 MiB
            // staging gap can't itself pay the requested 8 MiB window.
            let records = vec![(at(3)..at(6), movable), (at(9)..at(12), false)];
            plan_relocation(at(16), std::slice::from_ref(&stage), records,
                ALIGN, 4 * mib, 4 * mib, false, grant.then_some(8 * mib), grant)
        };
        assert!(choose(true, false).is_none());
        let selected = choose(true, true).unwrap();
        assert_eq!(selected.window, at(0)..at(9));
        let CopyPlacement::Packed { cursor } = selected.copies else { panic!("fits one gap") };
        assert!(cursor >= stage.start);
        assert!(cursor + 3 * mib <= selected.descriptor);
        assert!(selected.descriptor + ALIGN <= stage.end);
        assert!(choose(false, true).is_none());
    }

    #[test]
    fn discard_rescue_moves_a_larger_bridge_without_borrowing_or_moving_a_pin() {
        let mib = 1024 * 1024;
        let at = |i| DATA_START + i * mib;
        let staging = [at(20)..at(36)];
        let rows = |movable| vec![(at(4)..at(16), movable), (at(19)..at(20), false)];
        let floor = 18 * mib;
        assert!(plan_relocation(at(36), &staging, rows(true), ALIGN,
            15 * mib, 15 * mib, false, Some(floor), true)
            .is_none_or(|plan| plan.window.end - plan.window.start < floor));
        let plan = plan_contiguous_discard_rescue(at(36), &staging, rows(true), ALIGN, floor).unwrap();
        assert_eq!(plan.window, at(0)..at(19));
        assert_eq!(plan.descriptor + ALIGN, staging[0].end);
        let CopyPlacement::Packed { cursor } = plan.copies else { panic!("one staging gap") };
        assert!(cursor >= staging[0].start && cursor + 12 * mib <= plan.descriptor);
        assert!(plan_contiguous_discard_rescue(at(36), &staging, rows(false), ALIGN, floor).is_none());
        let fragmented = [at(20)..at(28), at(28)..at(36)];
        assert!(plan_contiguous_discard_rescue(at(36), &fragmented, rows(true), ALIGN, floor).is_none());
    }

    #[test]
    fn grant_relocation_keeps_a_whole_descriptor_and_two_disjoint_record_copies() {
        let at = |i| DATA_START + i * ALIGN;
        let staging = [at(12)..at(14), at(15)..at(16), at(17)..at(18)];
        let choose = |movable, floor, grant| {
            let records = vec![(at(2)..at(3), movable), (at(6)..at(7), true),
                (at(10)..at(12), false), (at(14)..at(15), false), (at(16)..at(17), false)];
            plan_relocation(at(18), &staging, records, 2 * ALIGN, 2 * ALIGN, 2 * ALIGN,
                false, floor, grant)
        };
        let floor = Some(10 * ALIGN);
        let plan = choose(true, floor, true).unwrap();
        assert_eq!(plan.window, at(0)..at(10));
        assert_eq!(plan.descriptor, at(12));
        let CopyPlacement::Scattered(placed) = plan.copies else { panic!("two separate gaps required") };
        assert_eq!(placed.keys().copied().collect::<Vec<_>>(), [at(2), at(6)]);
        let mut destinations: Vec<_> = placed.into_values().collect();
        destinations.sort_unstable();
        assert_eq!(destinations, [at(15), at(17)]);
        let pressure = choose(true, floor, false).unwrap();
        assert_eq!(pressure.window, plan.window);
        assert_eq!(pressure.descriptor, plan.descriptor);
        assert!(matches!(pressure.copies, CopyPlacement::Scattered(_)));
        assert!(choose(true, None, false).is_none());
        for grant in [false, true] {
            assert!(choose(false, floor, grant).is_none_or(|p| p.window.end - p.window.start < 10 * ALIGN));
        }
    }

    #[test]
    fn relocation_window_matches_all_aligned_ranges_in_a_fragmented_member() {
        let at = |sector| DATA_START + sector * ALIGN;
        let limit = at(12);
        let pack = at(5)..at(7);
        for keep in 0..1_u32 << 7 {
            let records: Vec<_> = (0..7)
                .map(|i| {
                    let sector = [0, 1, 3, 4, 7, 9, 10][i];
                    let start = at(sector) + 32;
                    let end = at(sector + 1) - 64;
                    (start..end, keep & (1 << i) == 0)
                })
                .chain([(limit..limit, false)])
                .collect();
            for budget in [0, ALIGN, 2 * ALIGN, 5 * ALIGN] {
                let mut expected = None;
                for start in 0..12 {
                    for end in start + 1..=12 {
                        let (start, end) = (at(start), at(end));
                        if start < pack.end && pack.start < end {
                            continue;
                        }
                        let copies = records
                            .iter()
                            .filter(|(r, _)| start < r.end && r.start < end)
                            .try_fold(0_u64, |sum, (r, movable)| {
                                movable.then(|| sum + r.end - r.start)
                            });
                        if let Some(copies) = copies.filter(|&bytes| bytes <= budget) {
                            expected = expected.max(Some((end - start, std::cmp::Reverse(copies))));
                        }
                    }
                }
                assert_eq!(
                    relocation_window(limit, &pack, &records, budget)
                        .map(|(r, bytes)| (r.end - r.start, std::cmp::Reverse(bytes))),
                    expected,
                );
            }
        }
    }

    #[test]
    fn cold_span_split_checks_exact_parent_before_reading_older_spans() {
        let file = tempfile::tempfile().unwrap();
        let path = Path::new("serial member");
        let limit = DATA_START + 4 * TARGET;
        file.set_len(limit).unwrap();
        let id = BlockStoreIdentity { pool_guid: [1; 16], device_guid: [2; 16] };
        Active::initialize(&file, path, id).unwrap();
        let (old, _, _) = Active::recover(&file, path, id, limit).unwrap();
        let first = old.prepare_seal(old.start + TARGET).unwrap().unwrap();
        first.stage(&file, path, RawPositionedIo::Recovery).unwrap();
        let first = first.publish(&file, path, RawPositionedIo::Recovery).unwrap();
        let new = first.prepare_seal(first.start + TARGET).unwrap().unwrap();
        new.stage(&file, path, RawPositionedIo::Recovery).unwrap();
        let at = new.next.selection.first_copy_offset();
        let mate = SELECTOR + ((at - SELECTOR) ^ ALIGN);
        file.write_all_at(&new.next.selection.encode(id), at).unwrap();
        let (selected, ranges, inventory) = Active::recover(&file, path, id, limit).unwrap();
        assert_eq!(selected.start, new.next.start);
        assert_eq!(ranges, [old.start..old.start + TARGET, first.start..first.start + TARGET]);
        assert!(inventory.is_none());

        let mut other = first.selection;
        other.tip.digest[0] ^= 1;
        file.write_all_at(&other.encode(id), mate).unwrap();
        assert!(matches!(Active::recover(&file, path, id, limit),
            Err(StoreError::InvalidOptions { reason: "raw span selector predecessor disagrees with descriptor" })));

        let nonadjacent = Selector { generation: new.next.selection.generation + 2, ..first.selection };
        file.write_all_at(&nonadjacent.encode(id), mate).unwrap();
        assert!(matches!(Active::recover(&file, path, id, limit),
            Err(StoreError::InvalidOptions { reason: "raw span selector generations disagree" })));
    }

    #[test]
    fn detached_checkpoint_never_clears_the_predecessors_records_before_selection() {
        let file = tempfile::tempfile().unwrap();
        let path = Path::new("checkpoint member");
        let limit = DATA_START + 64 * ALIGN;
        file.set_len(limit).unwrap();
        let id = BlockStoreIdentity {
            pool_guid: [1; 16],
            device_guid: [2; 16],
        };
        Active::initialize(&file, path, id).unwrap();
        let (old, _, _) = Active::recover(&file, path, id, limit).unwrap();
        let cursor = DATA_START + 58 * ALIGN;
        let original = [0x73; RECORD_HEADER_LEN_U64 as usize];
        file.write_all_at(&original, DATA_START).unwrap();
        let staging = largest_gap(
            &old.checkpoint_staging_gaps(cursor, limit, Vec::new())
                .unwrap(),
        )
        .unwrap();
        let payload = vec![0x31; ALIGN as usize];
        let descriptor = Active::checkpoint_metadata_start(&staging, payload.len() as u64).unwrap();
        let transition = old
            .prepare_checkpoint(limit, payload.clone(), descriptor, Vec::new())
            .unwrap()
            .unwrap();
        assert_eq!(transition.next.start, DATA_START);
        assert!(descriptor > cursor);
        transition.stage(&file, path, RawPositionedIo::Recovery).unwrap();
        file.sync_data().unwrap();

        let (still_old, _, inventory) = Active::recover(&file, path, id, limit).unwrap();
        assert_eq!(still_old.selection, old.selection);
        assert!(inventory.is_none());
        let mut observed = [0; RECORD_HEADER_LEN_U64 as usize];
        file.read_exact_at(&mut observed, DATA_START).unwrap();
        assert_eq!(observed, original);

        let selected = transition.next.selection;
        write_selector(&file, path, selected, id, selected.first_copy_offset(), RawPositionedIo::Recovery).unwrap();
        let (mut current, _, inventory) = Active::recover(&file, path, id, limit).unwrap();
        assert_eq!(current.selection, selected);
        assert_eq!(inventory.unwrap().payload, payload);
        assert!(current.repair_copy.is_some());
        file.read_exact_at(&mut observed, DATA_START).unwrap();
        assert_eq!(observed, original);
        current.repair_if_needed(&file, path).unwrap();
        assert!(Active::recover(&file, path, id, limit)
            .unwrap()
            .0
            .repair_copy
            .is_none());
    }

    #[test]
    fn repair_refuses_after_the_observed_survivor_disappears() {
        let file = tempfile::tempfile().unwrap();
        let path = Path::new("span repair member");
        let limit = DATA_START + 4 * ALIGN;
        file.set_len(limit).unwrap();
        let id = BlockStoreIdentity {
            pool_guid: [5; 16],
            device_guid: [6; 16],
        };
        Active::initialize(&file, path, id).unwrap();
        let erased = [0; SELECTOR_LEN];
        file.write_all_at(&erased, SELECTOR).unwrap();
        file.sync_data().unwrap();
        let (mut current, _, _) = Active::recover(&file, path, id, limit).unwrap();
        assert_eq!(current.repair_copy, Some(SELECTOR));

        file.write_all_at(&erased, SELECTOR + ALIGN).unwrap();
        file.sync_data().unwrap();
        assert!(matches!(
            current.repair_if_needed(&file, path),
            Err(StoreError::InvalidOptions {
                reason: CHECKPOINT_PREDECESSOR_CHANGED,
            })
        ));
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            let mut observed = [1; SELECTOR_LEN];
            file.read_exact_at(&mut observed, offset).unwrap();
            assert_eq!(observed, erased);
        }
    }

    #[test]
    fn transition_refuses_a_lost_predecessor_mate_before_selection() {
        let file = tempfile::tempfile().unwrap();
        let path = Path::new("span predecessor member");
        let limit = DATA_START + TARGET + 4 * ALIGN;
        file.set_len(limit).unwrap();
        let id = BlockStoreIdentity {
            pool_guid: [3; 16],
            device_guid: [4; 16],
        };
        Active::initialize(&file, path, id).unwrap();
        let (active, _, _) = Active::recover(&file, path, id, limit).unwrap();
        let transition = active.prepare_seal(DATA_START + TARGET).unwrap().unwrap();
        transition.stage(&file, path, RawPositionedIo::Recovery).unwrap();
        file.sync_data().unwrap();

        let predecessor = active.selection.encode(id);
        let erased = [0; SELECTOR_LEN];
        let lost = SELECTOR + (active.selection.generation % 2) * ALIGN;
        file.write_all_at(&erased, lost).unwrap();
        file.sync_data().unwrap();

        assert!(matches!(
            transition.publish(&file, path, RawPositionedIo::Recovery),
            Err(StoreError::InvalidOptions {
                reason: CHECKPOINT_PREDECESSOR_CHANGED,
            })
        ));
        let mut survivor = [0; SELECTOR_LEN];
        file.read_exact_at(&mut survivor, SELECTOR + ((lost - SELECTOR) ^ ALIGN))
            .unwrap();
        assert_eq!(survivor, predecessor);
        let mut missing = [1; SELECTOR_LEN];
        file.read_exact_at(&mut missing, lost).unwrap();
        assert_eq!(missing, erased);
    }
}
