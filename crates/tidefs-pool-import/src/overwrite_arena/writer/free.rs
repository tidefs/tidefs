// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::BTreeMap;

/// The complement of verified selected rows, minus grants in this import.
/// Store maximal half-open intervals rather than one entry per free grain.
#[cfg_attr(test, derive(Clone, Debug, Eq, PartialEq))]
pub(super) struct FreeGrains {
    limit: u64,
    count: u64,
    intervals: BTreeMap<u64, u64>,
}

impl FreeGrains {
    /// `occupied` comes from the ordered, geometry-checked selected map.
    pub(super) fn from_selected(limit: u64, occupied: impl Iterator<Item = u64>) -> Self {
        let mut free = Self { limit, count: 0, intervals: BTreeMap::new() };
        let mut start = 0;
        for grain in occupied {
            debug_assert!(start <= grain && grain < limit);
            free.add_gap(start, grain);
            start = grain + 1;
        }
        free.add_gap(start, limit);
        free
    }

    fn add_gap(&mut self, start: u64, end: u64) {
        if start < end {
            self.intervals.insert(start, end);
            self.count += end - start;
        }
    }

    pub(super) fn len(&self) -> u64 { self.count }

    pub(super) fn is_empty(&self) -> bool { self.count == 0 }

    pub(super) fn first(&self) -> Option<u64> {
        self.intervals.first_key_value().map(|(&start, _)| start)
    }

    pub(super) fn remove(&mut self, grain: u64) -> bool {
        let Some((&start, &end)) = self.intervals.range(..=grain).next_back() else { return false; };
        if grain >= end { return false; }
        self.intervals.remove(&start);
        self.count -= end - start;
        self.add_gap(start, grain);
        self.add_gap(grain + 1, end);
        true
    }

    pub(super) fn insert(&mut self, grain: u64) -> bool {
        if grain >= self.limit { return false; }
        let mut start = grain;
        let mut end = grain + 1;
        if let Some((&left, &right)) = self.intervals.range(..=grain).next_back() {
            if grain < right { return false; }
            if grain == right {
                self.intervals.remove(&left);
                self.count -= right - left;
                start = left;
            }
        }
        if let Some(right) = self.intervals.remove(&end) {
            self.count -= right - end;
            end = right;
        }
        self.add_gap(start, end);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_edits_match_free_membership_and_preserve_counts() {
        const LIMIT: usize = 8;
        for mask in 0..1 << LIMIT {
            let occupied = |g| mask & (1 << g) != 0;
            for point in 0..=LIMIT {
                let mut free = FreeGrains::from_selected(LIMIT as u64,
                    (0..LIMIT).filter(|&g| occupied(g)).map(|g| g as u64));
                assert_eq!(free.remove(point as u64), point < LIMIT && !occupied(point));
                assert_eq!(free.insert(point as u64), point < LIMIT);
                assert!(!free.insert(point as u64));
                let expected: Vec<_> = (0..LIMIT).filter(|&g| g == point || !occupied(g)).map(|g| g as u64).collect();
                assert_eq!(free.len(), expected.len() as u64);
                assert_eq!(free.first(), expected.first().copied());
                assert_eq!(free.intervals.iter().flat_map(|(&a, &b)| a..b).collect::<Vec<_>>(), expected);
            }
        }
    }
}
