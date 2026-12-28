// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Search projection of the selected raw inventory, not a replay authority.
//! Each binary allocation group stores its free prefix, suffix and largest
//! run. Uniform groups need no children; an update copies boundary paths.
use super::{raw_span, LocalObjectStore, ObjectLocation, ReceiptBoundPhysicalLifetime, ReclaimObjectKey, Result, StoreError};
use std::{cmp::Reverse, collections::BTreeMap, ops::Range, sync::Arc};

const ALIGN: u64 = raw_span::ALIGN;

fn invalid() -> StoreError {
    StoreError::InvalidOptions { reason: "indexed raw placement leaves member geometry or reuses a birth" }
}

fn width(r: &Range<u64>) -> u64 { r.end - r.start }
fn score(r: &Range<u64>) -> (u64, Reverse<u64>) { (width(r), Reverse(r.start)) }

#[derive(Clone, Debug)]
pub(super) struct Space {
    extent: Range<u64>,
    root: Group,
}

#[derive(Clone, Debug)]
enum Group {
    Free,
    Busy,
    Mixed(Arc<Split>),
}

#[derive(Debug)]
struct Split {
    left: Group,
    right: Group,
    prefix: u64,
    suffix: u64,
    largest: Range<u64>,
}

impl Group {
    fn prefix(&self, len: u64) -> u64 {
        match self { Self::Free => len, Self::Busy => 0, Self::Mixed(s) => s.prefix }
    }

    fn suffix(&self, len: u64) -> u64 {
        match self { Self::Free => len, Self::Busy => 0, Self::Mixed(s) => s.suffix }
    }

    fn largest(&self, span: Range<u64>) -> Range<u64> {
        match self { Self::Free => span, Self::Busy => span.start..span.start, Self::Mixed(s) => s.largest.clone() }
    }

    fn middle(span: &Range<u64>) -> u64 { span.start + (width(span) / ALIGN / 2) * ALIGN }

    fn update(&self, span: Range<u64>, range: &Range<u64>, free: bool) -> Self {
        if range.end <= span.start || span.end <= range.start { return self.clone(); }
        if (range.start <= span.start && span.end <= range.end)
            || matches!((self, free), (Self::Free, true) | (Self::Busy, false))
        {
            return if free { Self::Free } else { Self::Busy };
        }
        let at = Self::middle(&span);
        let (left, right) = match self { Self::Mixed(s) => (&s.left, &s.right), _ => (self, self) };
        let (a, b) = (span.start..at, at..span.end);
        let left = left.update(a.clone(), range, free);
        let right = right.update(b.clone(), range, free);
        match (&left, &right) {
            (Self::Free, Self::Free) => Self::Free,
            (Self::Busy, Self::Busy) => Self::Busy,
            _ => {
                let left_len = width(&a);
                let right_len = width(&b);
                let lp = left.prefix(left_len);
                let rs = right.suffix(right_len);
                let rp = right.prefix(right_len);
                let ls = left.suffix(left_len);
                let largest = [left.largest(a), at - ls..at + rp, right.largest(b)]
                    .into_iter().max_by_key(score).expect("three group summaries");
                Self::Mixed(Arc::new(Split {
                    left, right, largest,
                    prefix: lp + if lp == left_len { rp } else { 0 },
                    suffix: rs + if rs == right_len { ls } else { 0 },
                }))
            }
        }
    }

    /// Count whole slots, stopping at the caller's bound. Two children
    /// may each strand a partial slot that fits across their shared edge.
    fn slots(&self, span: Range<u64>, size: u64, need: u64) -> u64 {
        if need == 0 { return 0; }
        let contiguous = width(&self.largest(span.clone())) / size;
        if contiguous == 0 || contiguous >= need { return contiguous.min(need); }
        let Self::Mixed(split) = self else { return contiguous; };
        let at = Self::middle(&span);
        let low = split.left.slots(span.start..at, size, need);
        if low == need { return need; }
        let high = split.right.slots(at..span.end, size, need - low);
        if high == need - low { return need; }
        let tail = split.left.suffix(at - span.start) % size;
        let head = split.right.prefix(span.end - at) % size;
        // Both children reported their exact counts. They already paid
        // for full slots on each side of the crossing run.
        low + high + u64::from(tail >= size - head)
    }

    fn find(&self, span: Range<u64>, size: u64, high: bool) -> Option<Range<u64>> {
        if width(&self.largest(span.clone())) < size { return None; }
        let Self::Mixed(split) = self else {
            let start = if high { span.end - size } else { span.start };
            return Some(start..start + size);
        };
        let at = Self::middle(&span);
        let (a, b) = (span.start..at, at..span.end);
        let cross = || {
            let lo = at - split.left.suffix(width(&a));
            let hi = at + split.right.prefix(width(&b));
            (hi - lo >= size).then(|| if high { hi - size..hi } else { lo..lo + size })
        };
        if high {
            split.right.find(b.clone(), size, high).or_else(cross).or_else(|| split.left.find(a, size, high))
        } else {
            split.left.find(a.clone(), size, high).or_else(cross).or_else(|| split.right.find(b, size, high))
        }
    }
}

impl Space {
    pub(super) fn free(extent: Range<u64>) -> Self {
        debug_assert!(extent.start % ALIGN == 0 && extent.end % ALIGN == 0);
        Self { extent, root: Group::Free }
    }

    pub(super) fn take(&mut self, range: Range<u64>) { self.update(range, false); }
    pub(super) fn release(&mut self, range: Range<u64>) { self.update(range, true); }

    fn update(&mut self, range: Range<u64>, free: bool) {
        if range.is_empty() { return; }
        debug_assert!(range.start % ALIGN == 0 && range.end % ALIGN == 0);
        self.root = self.root.update(self.extent.clone(), &range, free);
    }

    pub(super) fn largest(&self) -> Range<u64> { self.root.largest(self.extent.clone()) }

    pub(super) fn fits(&self, slots: usize, bytes: u64) -> bool {
        bytes.checked_next_multiple_of(ALIGN).is_some_and(|size| size != 0
            && self.root.slots(self.extent.clone(), size, slots as u64) == slots as u64)
    }

    pub(super) fn find(&self, bytes: u64, high: bool) -> Option<Range<u64>> {
        let aligned = bytes.checked_next_multiple_of(ALIGN)?;
        if aligned == 0 { return None; }
        self.root.find(self.extent.clone(), aligned, high)
    }

    pub(super) fn exclude_bytes(&mut self, range: Range<u64>) {
        if range.is_empty() { return; }
        let lo = range.start / ALIGN * ALIGN;
        let hi = range.end.checked_next_multiple_of(ALIGN).unwrap_or(self.extent.end);
        self.take(lo..hi);
    }

    pub(super) fn within(&self, range: &Range<u64>) -> Self {
        let mut view = self.clone();
        view.take(self.extent.start..range.start);
        view.take(range.end..self.extent.end);
        view
    }

    pub(super) fn contains_free(&self, range: &Range<u64>) -> bool {
        !range.is_empty() && range.start >= self.extent.start && range.end <= self.extent.end
            && range.start % ALIGN == 0 && range.end % ALIGN == 0
            && self.within(range).largest() == *range
    }

    /// Staging excludes old replay/metadata; those bytes are only available
    /// in the selected successor. If a staged descriptor can avoid the
    /// largest successor gap, it preserves it. Otherwise its two feasible
    /// extremes inside that gap maximize the surviving prefix or suffix.
    pub(super) fn successor(&self, staging: &Self, metadata: u64) -> Option<(u64, Range<u64>)> {
        let largest = self.largest();
        if width(&largest) < ALIGN { return None; }
        let mut outside = staging.clone();
        outside.take(largest.clone());
        if let Some(descriptor) = outside.find(metadata, true) {
            return Some((descriptor.start, largest));
        }
        let inside = staging.within(&largest);
        [false, true].into_iter().filter_map(|high| {
            let descriptor = inside.find(metadata, high)?;
            let mut successor = self.clone();
            let at = descriptor.start;
            successor.take(descriptor);
            let window = successor.largest();
            (width(&window) >= ALIGN).then_some((at, window))
        }).max_by_key(|(at, window)| (score(window), *at))
    }
}

/// Retired births remain here until the authoritative checked projection
/// actually omits them. Identity, not an address or a logical key, binds
/// a reuse nomination; this map never decides whether a birth is retired.
#[derive(Debug)]
pub(super) struct Selected {
    limit: u64,
    revision: u64,
    births: BTreeMap<u64, ObjectLocation>,
    // Keep only the birth at each start, not a second copy of the
    // location. End, key and length come from that same checked birth.
    starts: BTreeMap<u64, u64>,
    bytes: u64,
    space: Space,
}

impl Selected {
    pub(super) fn empty(limit: u64) -> Self {
        Self {
            limit,
            revision: 0,
            births: BTreeMap::new(),
            starts: BTreeMap::new(),
            bytes: 0,
            space: Space::free(raw_span::DATA_START..limit / ALIGN * ALIGN),
        }
    }

    pub(super) fn at_birth(&self, sequence: u64) -> Result<ObjectLocation> {
        self.births.get(&sequence).copied().ok_or_else(invalid)
    }

    fn end(&self, birth: u64) -> u64 {
        let row = self.births[&birth];
        // Insert/project validated both the addition and the member limit.
        row.record_offset + LocalObjectStore::checked_record_total_len_u64(row.payload_len)
    }

    /// Half-open intersection, including a record straddling the low edge.
    /// A record ending exactly at that edge is not a neighbor to move.
    pub(super) fn intersecting(&self, range: Range<u64>) -> impl Iterator<Item = ObjectLocation> + '_ {
        let lo = if range.start >= range.end { range.end } else {
            self.starts.range(..range.start).next_back()
                .filter(|(_, birth)| self.end(**birth) > range.start)
                .map_or(range.start, |(&start, _)| start)
        };
        self.starts.range(lo..range.end).map(|(_, birth)| self.births[birth])
    }

    pub(super) fn insert(&mut self, location: ObjectLocation) -> Result<()> {
        let end = location.record_offset.checked_add(LocalObjectStore::checked_record_total_len_u64(location.payload_len))
            .filter(|&end| end <= self.limit && location.record_offset >= raw_span::DATA_START)
            .ok_or_else(invalid)?;
        if let Some(previous) = self.births.get(&location.sequence) {
            if *previous == location { return Ok(()); }
            return Err(invalid());
        }
        let start = location.record_offset;
        if self.starts.range(..=start).next_back().is_some_and(|(_, &birth)| self.end(birth) > start)
            || self.starts.range(start..end).next().is_some()
        { return Err(invalid()); }
        let bytes = self.bytes.checked_add(end - start).ok_or_else(invalid)?;
        self.revision = self.revision.checked_add(1).ok_or_else(invalid)?;
        self.starts.insert(start, location.sequence);
        self.bytes = bytes;
        self.space.exclude_bytes(location.record_offset..end);
        self.births.insert(location.sequence, location);
        Ok(())
    }

    /// Compute the successor against an unchanged predecessor. Do not fork
    /// either BTreeMap: only the sector root and the affected rows travel.
    pub(super) fn project(&self, lifetimes: &BTreeMap<ReclaimObjectKey, ReceiptBoundPhysicalLifetime>,
        omit: &[ObjectLocation], copies: &[(ObjectLocation, ObjectLocation)],
    ) -> Result<Projection> {
        let mut removed = BTreeMap::new();
        let mut moved = BTreeMap::<u64, (u64, ReceiptBoundPhysicalLifetime)>::new();
        let mut space = self.space.clone();
        let mut bytes = self.bytes;
        for (old, next) in omit.iter().map(|old| (*old, None))
            .chain(copies.iter().map(|&(from, to)| (from, Some(to))))
        {
            let start = old.record_offset;
            let lifetime = ReceiptBoundPhysicalLifetime::from_location(old.key, old);
            let id = lifetime.reclaim_object_id;
            if !self.contains(old) || lifetimes.get(&id) != Some(&lifetime)
                || removed.insert(start, (old.sequence, id)).is_some()
            { return Err(invalid()); }
            let Some(to) = next else {
                bytes = bytes.checked_sub(self.end(old.sequence) - start).ok_or_else(invalid)?;
                continue;
            };
            let mut relocated = old;
            relocated.record_offset = to.record_offset;
            relocated.payload_offset = to.record_offset.checked_add(super::RECORD_HEADER_LEN_U64).ok_or_else(invalid)?;
            if to != relocated || to.record_offset < raw_span::DATA_START { return Err(invalid()); }
            let at = to.record_offset;
            let end = at.checked_add(LocalObjectStore::checked_record_total_len_u64(to.payload_len))
                .filter(|&end| end <= self.limit).ok_or_else(invalid)?;
            // Nothing being omitted can serve as relocation scratch. Exact
            // offsets, not aligned extents, allow packed neighbors to coexist.
            if self.starts.range(..end).next_back().is_some_and(|(_, &birth)| self.end(birth) > at)
                || moved.range(..end).next_back().is_some_and(|(_, (hi, _))| *hi > at)
            { return Err(invalid()); }
            moved.insert(at, (end, ReceiptBoundPhysicalLifetime { location: to, ..lifetime }));
        }
        // Releasing each record in isolation misses a shared sector when
        // both neighbors disappear. Close a run only on a surviving frame.
        let mut first = None;
        for &at in removed.keys() {
            let low = *first.get_or_insert(at);
            let end = self.end(*self.starts.get(&at).ok_or_else(invalid)?);
            let next = self.starts.range(end..).next().map(|(&start, _)| start);
            if next.is_some_and(|start| removed.contains_key(&start)) { continue; }
            first = None;
            let previous = self.starts.range(..low).next_back().map(|(_, &birth)| self.end(birth))
                .unwrap_or(space.extent.start);
            let lo = (low / ALIGN * ALIGN).max(previous.checked_next_multiple_of(ALIGN).ok_or_else(invalid)?);
            let hi = end.checked_next_multiple_of(ALIGN).unwrap_or(space.extent.end)
                .min(next.unwrap_or(space.extent.end) / ALIGN * ALIGN);
            space.release(lo..hi);
        }
        for (&at, &(end, _)) in &moved { space.exclude_bytes(at..end); }
        let next = self.revision.checked_add(1).ok_or_else(invalid)?;
        let count = self.births.len().checked_sub(omit.len()).ok_or_else(invalid)?;
        Ok(Projection { space, removed, moved, next, count, bytes })
    }

    pub(super) fn contains(&self, location: ObjectLocation) -> bool {
        self.births.get(&location.sequence) == Some(&location)
    }

    pub(super) fn space(&self) -> &Space { &self.space }

    pub(super) fn quote(&self) -> (Space, usize) { (self.space.clone(), self.births.len()) }
}

/// Private changes scoped to a frozen transition. No fallible choice of
/// placement, record identity or lifetime remains after `project`.
pub(super) struct Projection {
    next: u64,
    count: usize,
    bytes: u64,
    space: Space,
    removed: BTreeMap<u64, (u64, ReclaimObjectKey)>,
    moved: BTreeMap<u64, (u64, ReceiptBoundPhysicalLifetime)>,
}

impl Projection {
    pub(super) fn totals(&self) -> (usize, u64) { (self.count, self.bytes) }

    pub(super) fn accepts(&self, base: &Selected, records: usize) -> bool {
        self.count == records && base.revision.checked_add(1) == Some(self.next)
    }

    pub(super) fn space(&self) -> &Space { &self.space }

    pub(super) fn install(self, selected: &mut Selected,
        lifetimes: &mut BTreeMap<ReclaimObjectKey, ReceiptBoundPhysicalLifetime>)
    {
        for (start, (birth, id)) in self.removed {
            selected.starts.remove(&start);
            selected.births.remove(&birth);
            lifetimes.remove(&id);
        }
        for (start, (_, lifetime)) in self.moved {
            selected.starts.insert(start, lifetime.location.sequence);
            selected.births.insert(lifetime.location.sequence, lifetime.location);
            lifetimes.insert(lifetime.reclaim_object_id, lifetime);
        }
        selected.revision = self.next;
        selected.bytes = self.bytes;
        selected.space = self.space;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_watermark_counts_whole_grants_across_separated_runs() {
        const PAGES: usize = 8;
        let start = raw_span::DATA_START;
        for mask in 0..1usize << PAGES {
            let mut space = Space::free(start..start + PAGES as u64 * ALIGN);
            let mut free = [true; PAGES];
            for (page, vacant) in free.iter_mut().enumerate() {
                if mask & (1 << page) != 0 {
                    *vacant = false;
                    let at = start + page as u64 * ALIGN;
                    space.take(at..at + ALIGN);
                }
            }
            for pages in 1..=PAGES {
                let expected: usize = free.split(|&vacant| !vacant).map(|run| run.len() / pages).sum();
                for need in 0..=PAGES + 1 {
                    assert_eq!(space.fits(need, pages as u64 * ALIGN), need <= expected,
                        "mask={mask:08b} width={pages} need={need}");
                }
            }
        }
    }

    #[test]
    fn indexed_birth_moves_without_changing_totals_or_releasing_a_neighbor() {
        let start = raw_span::DATA_START;
        let key = super::super::ObjectKey::from_name(b"two births of one packed key");
        let row = |sequence, record_offset| ObjectLocation {
            key, sequence, segment_id: 0, record_offset,
            payload_offset: record_offset + super::super::RECORD_HEADER_LEN_U64,
            payload_len: 20, payload_checksum: super::super::IntegrityDigest64(0),
        };
        let width = LocalObjectStore::checked_record_total_len_u64(20);
        let old = row(5, start);
        let keep = row(9, start + width);
        let moved = row(9, start + 2 * ALIGN);
        let mut selected = Selected::empty(start + 8 * ALIGN);
        let mut lifetimes = BTreeMap::new();
        for location in [old, keep] {
            selected.insert(location).unwrap();
            let lifetime = ReceiptBoundPhysicalLifetime::from_location(key, location);
            lifetimes.insert(lifetime.reclaim_object_id, lifetime);
        }
        assert_eq!(selected.intersecting(start + width..start + 2 * width).collect::<Vec<_>>(), vec![keep]);
        assert_eq!(selected.intersecting(start + width - 1..start + width + 1).collect::<Vec<_>>(), vec![old, keep]);
        assert!(selected.intersecting(start + width..start + width).next().is_none());

        let omit_only = selected.project(&lifetimes, &[old], &[]).unwrap();
        assert_eq!(omit_only.totals(), (1, width));
        assert!(!omit_only.space().contains_free(&(start..start + ALIGN)));
        let with_move = selected.project(&lifetimes, &[old], &[(keep, moved)]).unwrap();
        assert_eq!(with_move.totals(), (1, width));
        assert!(with_move.space().contains_free(&(start..start + ALIGN)));
        with_move.install(&mut selected, &mut lifetimes);
        assert!(selected.at_birth(old.sequence).is_err());
        assert_eq!(selected.at_birth(keep.sequence).unwrap(), moved);
        assert_eq!(selected.intersecting(start..start + 8 * ALIGN).collect::<Vec<_>>(), vec![moved]);
    }
}
