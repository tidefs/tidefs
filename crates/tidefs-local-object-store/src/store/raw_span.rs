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

pub(super) const ALIGN: u64 = 4096;
// A seal leaves a terminal header, aligns the descriptor, then starts the
// next span one sector after it. Use this bound before a separate barrier.
pub(super) const MAX_SEAL_GAP: u64 = RECORD_HEADER_LEN_U64 + 2 * ALIGN - 1;
pub(super) const TARGET: u64 = 8 * 1024 * 1024;
// Do not pay for a pressure copy unless it reopens a useful data window.
// This is a placement floor, not a quote or promise for the next write.
pub(super) const ACTIVATION_DATA_FLOOR: u64 = 1024 * 1024;
pub(super) const SELECTOR: u64 =
    (super::BLOCK_DEVICE_DATA_REGION_OFFSET + super::BLOCK_DATA_FORMAT_HEADER_SIZE).div_ceil(ALIGN)
        * ALIGN;
pub(super) const SLOTS_END: u64 = SELECTOR + 2 * ALIGN;
pub(super) const DATA_START: u64 = super::raw_receipt_selection::DATA_START;
const POINTER_LEN: usize = 40;
const SELECTOR_MAGIC: &[u8; 8] = b"TFRAWSEL";
const DESCRIPTOR_MAGIC: &[u8; 8] = b"TFRAWDES";
const DIGEST_LEN: usize = 32;
const SELECTOR_LEN: usize = 8 + 8 + POINTER_LEN + DIGEST_LEN;
pub(super) const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;
pub(super) const CHECKPOINT_PREDECESSOR_CHANGED: &str = "raw checkpoint predecessor selection changed";
const DESCRIPTOR_BODY_LEN: usize = 8 + 8 + 8 + 8 + POINTER_LEN + 8 + DIGEST_LEN;
const DESCRIPTOR_LEN: usize = DESCRIPTOR_BODY_LEN + DIGEST_LEN;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pointer {
    offset: u64,
    digest: [u8; DIGEST_LEN],
}

impl Pointer {
    fn decode(bytes: &[u8]) -> Self {
        Self {
            offset: number(&bytes[..8]),
            digest: bytes[8..].try_into().unwrap(),
        }
    }

    fn write(self, bytes: &mut [u8]) {
        bytes[..8].copy_from_slice(&self.offset.to_le_bytes());
        bytes[8..].copy_from_slice(&self.digest);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selector {
    generation: u64,
    tip: Pointer,
}

impl Selector {
    const GENESIS: Self = Self {
        generation: 1,
        tip: Pointer {
            offset: 0,
            digest: [0; DIGEST_LEN],
        },
    };

    fn first_copy_offset(self) -> u64 {
        SELECTOR + (self.generation % 2) * ALIGN
    }

    fn encode(self, id: BlockStoreIdentity) -> [u8; SELECTOR_LEN] {
        let mut bytes = [0; SELECTOR_LEN];
        bytes[..8].copy_from_slice(SELECTOR_MAGIC);
        bytes[8..16].copy_from_slice(&self.generation.to_le_bytes());
        self.tip.write(&mut bytes[16..56]);
        seal(id, &mut bytes);
        bytes
    }

    fn decode(bytes: &[u8; SELECTOR_LEN], id: BlockStoreIdentity) -> Option<Self> {
        if &bytes[..8] != SELECTOR_MAGIC || !valid_digest(id, bytes) {
            return None;
        }
        let selection = Self {
            generation: number(&bytes[8..16]),
            tip: Pointer::decode(&bytes[16..56]),
        };
        if selection == Self::GENESIS || (selection.generation > 1 && selection.tip.offset != 0) {
            Some(selection)
        } else {
            None
        }
    }
}

fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

fn digest(id: BlockStoreIdentity, bytes: &[u8]) -> [u8; DIGEST_LEN] {
    let mut hash = blake3::Hasher::new();
    hash.update(&id.pool_guid);
    hash.update(&id.device_guid);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

fn seal(id: BlockStoreIdentity, bytes: &mut [u8]) {
    let (body, stored) = bytes.split_at_mut(bytes.len() - DIGEST_LEN);
    stored.copy_from_slice(&digest(id, body));
}

fn valid_digest(id: BlockStoreIdentity, bytes: &[u8]) -> bool {
    let (body, stored) = bytes.split_at(bytes.len() - DIGEST_LEN);
    stored == digest(id, body)
}

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Active {
    id: BlockStoreIdentity,
    selection: Selector,
    pub start: u64,
    pub end: u64,
    checkpoint_metadata_end: Option<u64>,
    repair_copy: Option<u64>,
}

impl Active {
    pub(super) fn initialize(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<()> {
        for offset in [SELECTOR, SELECTOR + ALIGN] {
            file.write_all_at(&Selector::GENESIS.encode(id), offset)
                .map_err(|source| io_error("initialize raw span selector", path, source))?;
        }
        Ok(())
    }

    pub(super) fn recover(
        file: &File,
        path: &Path,
        id: BlockStoreIdentity,
        limit: u64,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        Self::recover_with_expected_selection(file, path, id, limit, None)
    }

    pub(super) fn verify_checkpoint_predecessor(
        self,
        file: &File,
        path: &Path,
        limit: u64,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        Self::recover_with_expected_selection(file, path, self.id, limit, Some(self))
    }

    fn recover_with_expected_selection(
        file: &File,
        path: &Path,
        id: BlockStoreIdentity,
        limit: u64,
        expected: Option<Self>,
    ) -> Result<(Self, Vec<Range<u64>>, Option<Checkpoint>)> {
        let read = if expected.is_some() {
            RawPositionedIo::SingleAttempt
        } else {
            RawPositionedIo::Recovery
        };
        let mut copies = [None; 2];
        let mut read_error = None;
        let mut selection_differs = false;
        for (i, offset) in [SELECTOR, SELECTOR + ALIGN].into_iter().enumerate() {
            let mut bytes = [0; SELECTOR_LEN];
            match read.read_at(file, &mut bytes, offset) {
                Ok(()) => {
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
        if expected.is_some() {
            if let Some(source) = read_error {
                return Err(io_error("read raw span selector", path, source));
            }
        }
        let (selection, predecessor) = match copies {
            [None, None] => {
                return Err(match read_error {
                    Some(source) => io_error("read raw span selector", path, source),
                    None => invalid("no valid raw span selector"),
                });
            }
            [Some(a), None] | [None, Some(a)] => (a, None),
            [Some(a), Some(b)] if a == b => (a, None),
            [Some(a), Some(b)] => {
                let (older, newer) = if a.generation < b.generation {
                    (a, b)
                } else {
                    (b, a)
                };
                if older.generation.checked_add(1) != Some(newer.generation) {
                    return Err(invalid("raw span selector generations disagree"));
                }
                (newer, Some(older))
            }
        };
        let mut active_start = DATA_START;
        let mut ranges = Vec::new();
        let mut tip = selection.tip;
        let mut generation = selection.generation;
        let mut checkpoint = None;
        let mut checkpoint_metadata_end = None;
        let mut active_end = limit;
        let mut newer_start = None;
        while generation > 1 {
            if tip.offset < DATA_START
                || tip.offset % ALIGN != 0
                || tip.offset.checked_add(ALIGN).is_none_or(|end| end > limit)
            {
                return Err(invalid("raw span descriptor leaves member geometry"));
            }
            let mut bytes = [0; DESCRIPTOR_LEN];
            read.read_at(file, &mut bytes, tip.offset)
                .map_err(|source| io_error("read raw span descriptor", path, source))?;
            if &bytes[..8] != DESCRIPTOR_MAGIC
                || !valid_digest(id, &bytes)
                || bytes[DESCRIPTOR_BODY_LEN..] != tip.digest
                || number(&bytes[8..16]) != generation
            {
                return Err(invalid("invalid selected raw span descriptor"));
            }
            let start = number(&bytes[16..24]);
            let end = number(&bytes[24..32]);
            let previous = Pointer::decode(&bytes[32..72]);
            let checkpoint_len = number(&bytes[72..80]);
            let checkpoint_digest = &bytes[80..DESCRIPTOR_BODY_LEN];
            if generation == selection.generation && predecessor.is_some_and(|p| p.tip != previous)
            {
                return Err(invalid(
                    "raw span selector predecessor disagrees with descriptor",
                ));
            }
            if checkpoint_len != 0 {
                // A checkpoint ends the chain. Its descriptor owns both the
                // inventory extent and the only writable interval, not a
                // physical end inherited from the predecessor's append log.
                let metadata_end = inventory_end(tip.offset, checkpoint_len)
                    .filter(|&address| address <= limit)
                    .ok_or_else(|| invalid("selected raw checkpoint metadata leaves member"))?;
                if generation != selection.generation
                    || checkpoint_len > MAX_CHECKPOINT_BYTES as u64
                    || (tip.offset < end && start < metadata_end)
                    || !valid_window(start, end, limit)
                {
                    return Err(invalid("selected raw checkpoint window has invalid bounds"));
                }
                let mut payload = vec![0; checkpoint_len as usize];
                read.read_at(file, &mut payload, tip.offset + ALIGN)
                    .map_err(|source| io_error("read selected raw checkpoint", path, source))?;
                if blake3::hash(&payload).as_bytes() != checkpoint_digest {
                    return Err(invalid("selected raw checkpoint digest differs"));
                }
                active_start = start;
                active_end = end;
                checkpoint_metadata_end = Some(metadata_end);
                checkpoint = Some(Checkpoint {
                    device_end: limit,
                    metadata: tip.offset..metadata_end,
                    window: start..end,
                    payload,
                });
                break;
            }
            let Some((descriptor, next)) = successor(start, end, limit) else {
                return Err(invalid("raw span descriptor has invalid bounds"));
            };
            if descriptor != tip.offset {
                return Err(invalid("raw span descriptor is not after its records"));
            }
            if generation == selection.generation {
                active_start = next;
            }
            if newer_start.is_some_and(|newer| newer != next)
                || (generation == 2 && (previous != Pointer::default() || start != DATA_START))
                || (generation > 2 && previous.offset >= start)
            {
                return Err(invalid("raw span descriptors overlap or leave a gap"));
            }
            if checkpoint_digest.iter().any(|byte| *byte != 0) {
                return Err(invalid("noncanonical raw span descriptor"));
            }
            newer_start = Some(start);
            ranges.push(start..end);
            tip = previous;
            generation -= 1;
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
        }) {
            return Err(invalid(CHECKPOINT_PREDECESSOR_CHANGED));
        }
        ranges.reverse();
        Ok((
            Self {
                id,
                selection,
                start: active_start,
                end: active_end,
                checkpoint_metadata_end,
                repair_copy: copies
                    .iter()
                    .position(|copy| *copy != Some(selection))
                    .map(|index| SELECTOR + index as u64 * ALIGN),
            },
            ranges,
            checkpoint,
        ))
    }

    pub(super) fn identity(self) -> BlockStoreIdentity {
        self.id
    }

    #[cfg(test)]
    pub(super) fn selector_bytes(self) -> [u8; SELECTOR_LEN] {
        self.selection.encode(self.id)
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
            write_selector(file, path, self.selection, self.id, offset, RawPositionedIo::Recovery)?;
            // The repair sync can expose loss of the original witness.
            // Do not admit appends until both copies verify after that sync.
            verify_written_selector(file, path, survivor, &expected, RawPositionedIo::SingleAttempt)?;
            self.repair_copy = None;
        }
        Ok(())
    }

    pub(super) fn epoch(self) -> u64 {
        self.checkpoint_metadata_end
            .map_or(0, |_| self.selection.generation)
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

    pub(super) fn prepare_seal(self, cursor: u64) -> Result<Option<Transition>> {
        if self.serial_seal_gap_bound() == 0 {
            // The selected checkpoint already bounds replay to this window.
            return Ok(None);
        }
        let Some((descriptor, start)) = successor(self.start, cursor, self.end) else {
            return Ok(None);
        };
        self.transition(descriptor, self.start..cursor, start..self.end, Vec::new())
            .map(Some)
    }

    pub(super) fn checkpoint_staging_gaps(
        self,
        cursor: u64,
        limit: u64,
        mut held: Vec<Range<u64>>,
    ) -> Result<Vec<Range<u64>>> {
        let stop = cursor
            .checked_add(RECORD_HEADER_LEN_U64)
            .filter(|&stop| self.start <= cursor && stop <= self.end)
            .ok_or_else(|| invalid("raw predecessor has no valid stop header address"))?;
        if let Some(metadata_end) = self.checkpoint_metadata_end {
            held.push(self.selection.tip.offset..metadata_end);
            held.push(self.start..stop);
        } else {
            held.push(DATA_START..stop);
        }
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

    pub(super) fn plan_direct_checkpoint(
        limit: u64,
        payload_len: u64,
        staging: &[Range<u64>],
        retained: Vec<Range<u64>>,
    ) -> Option<(u64, Range<u64>)> {
        let metadata = Self::checkpoint_metadata_bytes(payload_len)?;
        direct_checkpoint_placement(staging, &free_gaps(limit, retained), metadata)
    }

    pub(super) fn checkpoint_window(
        limit: u64,
        payload_len: u64,
        descriptor: u64,
        mut retained: Vec<Range<u64>>,
    ) -> Option<Range<u64>> {
        // Metadata and copied records are staged in predecessor-free
        // space. The new append window is merely named, never written
        // until both copies verify. Old bytes in it cannot match its epoch.
        retained.push(descriptor..inventory_end(descriptor, payload_len)?);
        largest_gap(&free_gaps(limit, retained))
    }

    pub(super) fn checkpoint_transition(
        self,
        descriptor: u64,
        window: Range<u64>,
        payload: Vec<u8>,
    ) -> Result<Transition> {
        self.transition(descriptor, window.clone(), window, payload)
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
            .map(|window| self.checkpoint_transition(descriptor, window, payload))
            .transpose()
    }

    fn transition(
        self,
        offset: u64,
        range: Range<u64>,
        window: Range<u64>,
        payload: Vec<u8>,
    ) -> Result<Transition> {
        let generation = self
            .selection
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("raw span generation exhausted"))?;
        let checkpoint_metadata_end = if payload.is_empty() {
            None
        } else {
            Some(
                inventory_end(offset, payload.len() as u64)
                    .ok_or_else(|| invalid("raw checkpoint metadata end overflows"))?,
            )
        };
        let mut bytes = [0; DESCRIPTOR_LEN];
        bytes[..8].copy_from_slice(DESCRIPTOR_MAGIC);
        bytes[8..16].copy_from_slice(&generation.to_le_bytes());
        bytes[16..24].copy_from_slice(&range.start.to_le_bytes());
        bytes[24..32].copy_from_slice(&range.end.to_le_bytes());
        self.selection.tip.write(&mut bytes[32..72]);
        if !payload.is_empty() {
            bytes[72..80].copy_from_slice(&(payload.len() as u64).to_le_bytes());
            bytes[80..DESCRIPTOR_BODY_LEN].copy_from_slice(blake3::hash(&payload).as_bytes());
        }
        seal(self.id, &mut bytes);
        let tip = Pointer {
            offset,
            digest: bytes[DESCRIPTOR_BODY_LEN..].try_into().unwrap(),
        };
        Ok(Transition {
            predecessor: self.selection,
            next: Self {
                id: self.id,
                selection: Selector { generation, tip },
                start: window.start,
                end: window.end,
                checkpoint_metadata_end,
                repair_copy: None,
            },
            payload,
            bytes,
        })
    }
}

fn successor(start: u64, end: u64, limit: u64) -> Option<(u64, u64)> {
    if start < DATA_START || end.checked_sub(start)? < TARGET {
        return None;
    }
    let descriptor = end
        .checked_add(RECORD_HEADER_LEN_U64)?
        .checked_next_multiple_of(ALIGN)?;
    let next = descriptor.checked_add(ALIGN)?;
    (next.checked_add(ALIGN)? <= limit).then_some((descriptor, next))
}

fn inventory_end(descriptor: u64, len: u64) -> Option<u64> {
    descriptor
        .checked_add(ALIGN)?
        .checked_add(len)?
        .checked_next_multiple_of(ALIGN)
}

fn valid_window(start: u64, end: u64, limit: u64) -> bool {
    start % ALIGN == 0
        && end % ALIGN == 0
        && end <= limit
        && end.checked_sub(start).is_some_and(|len| len >= ALIGN)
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

/// The staging gaps exclude the predecessor; the successor gaps exclude
/// only retained records. Both lists are sorted and sector aligned. Place
/// metadata at either edge of a staging gap: an interior position cannot
/// leave a larger contiguous window. Only the occupied gap is split.
fn direct_checkpoint_placement(
    staging: &[Range<u64>],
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

pub(super) struct RelocationPlan {
    pub window: Range<u64>,
    pub copies_start: u64,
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
    if !empty && movable <= TARGET && direct >= previous {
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
                    copies_start: start,
                    descriptor: start + budget,
                };
                if net > score {
                    score = net;
                    best = Some(plan());
                }
                if pressure_floor.is_some_and(|floor| window >= floor) {
                    let rank = (bytes, std::cmp::Reverse(window));
                    if pressure.as_ref().is_none_or(|(current, _)| rank < *current) {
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
        if best.as_ref().is_none_or(|best| {
            pressure_floor.is_some_and(|floor| best.window.end - best.window.start < floor)
        }) {
            return Some(plan);
        }
    }
    best
}

pub(super) struct Checkpoint {
    pub device_end: u64,
    pub metadata: Range<u64>,
    pub window: Range<u64>,
    pub payload: Vec<u8>,
}

pub(super) struct Transition {
    predecessor: Selector,
    pub next: Active,
    bytes: [u8; DESCRIPTOR_LEN],
    payload: Vec<u8>,
}

impl Transition {
    pub(super) fn checkpoint_bytes(&self) -> u64 {
        self.payload.len() as u64
    }

    pub(super) fn stage(&self, file: &File, path: &Path, positioned: RawPositionedIo) -> Result<()> {
        // A selected inventory can name a write range overlapping old
        // records: only virgin serial seals may clear the successor early.
        if !self.payload.is_empty() {
            positioned.write_at(file, &self.payload, self.next.selection.tip.offset + ALIGN)
                .map_err(|source| io_error("write raw checkpoint", path, source))?;
        } else {
            positioned.write_at(file, &[0; RECORD_HEADER_LEN_U64 as usize], self.next.start)
                .map_err(|source| io_error("initialize raw span successor", path, source))?;
        }
        positioned.write_at(file, &self.bytes, self.next.selection.tip.offset)
            .map_err(|source| io_error("write raw span descriptor", path, source))
    }

    pub(super) fn publish(self, file: &File, path: &Path, positioned: RawPositionedIo) -> Result<Active> {
        if !self.payload.is_empty() {
            let mut observed = vec![0; self.payload.len()];
            positioned.read_at(file, &mut observed, self.next.selection.tip.offset + ALIGN)
                .map_err(|source| io_error("verify raw checkpoint", path, source))?;
            if observed != self.payload {
                return Err(invalid("raw checkpoint changed after sync"));
            }
        }
        if self.payload.is_empty() {
            let mut successor = [0; RECORD_HEADER_LEN_U64 as usize];
            positioned.read_at(file, &mut successor, self.next.start)
                .map_err(|source| io_error("verify raw span successor", path, source))?;
            if successor.iter().any(|byte| *byte != 0) {
                return Err(invalid("raw span successor was not empty after sync"));
            }
        }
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
        let first = self.next.selection.first_copy_offset();
        let second = SELECTOR + ((first - SELECTOR) ^ ALIGN);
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
                    let actual = direct_checkpoint_placement(&staging, &successor, metadata);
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
