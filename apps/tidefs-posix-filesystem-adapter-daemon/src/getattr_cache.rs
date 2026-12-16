// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::workers_meta::FuseAttrOut;
use hashbrown::HashMap;
use std::{
    collections::hash_map::RandomState,
    time::{Duration, Instant},
};
use tidefs_cache_core::{BudgetCategory::InodeState, BudgetPartitionKey, Governor};

type Entries = HashMap<u64, (FuseAttrOut, Instant), RandomState>;

// These are adapter reply probes, not engine inode ARC lookups. Keep
// counters under the table lock; only status and detach combine mounts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct GetattrActivity {
    hits: u64,
    misses: u64,
    expired_misses: u64,
    fills: u64,
    refused_fills: u64,
}

impl GetattrActivity {
    pub(crate) fn plus(self, other: Self) -> Self {
        Self {
            hits: self.hits.saturating_add(other.hits),
            misses: self.misses.saturating_add(other.misses),
            expired_misses: self.expired_misses.saturating_add(other.expired_misses),
            fills: self.fills.saturating_add(other.fills),
            refused_fills: self.refused_fills.saturating_add(other.refused_fills),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub(crate) struct GetattrSample {
    pub(crate) activity: GetattrActivity,
    entries: u64,
    table_bytes: u64,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct GetattrResidency {
    entries: u64,
    table_bytes: u64,
}

impl std::fmt::Display for GetattrResidency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "entries={} table_bytes={}", self.entries, self.table_bytes)
    }
}

impl GetattrSample {
    pub(crate) fn residency(self) -> GetattrResidency {
        GetattrResidency { entries: self.entries, table_bytes: self.table_bytes }
    }

    pub(crate) fn plus(self, other: Self) -> Self {
        Self {
            activity: self.activity.plus(other.activity),
            entries: self.entries.saturating_add(other.entries),
            table_bytes: self.table_bytes.saturating_add(other.table_bytes),
        }
    }
}

impl std::fmt::Display for GetattrSample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let a = self.activity;
        write!(f, "hits={} misses={} expired_misses={} fills={} refused_fills={} entries={} table_bytes={}",
            a.hits, a.misses, a.expired_misses, a.fills, a.refused_fills, self.entries, self.table_bytes)
    }
}

#[derive(Default)]
pub(crate) struct GetattrCache {
    entries: Entries,
    peak_entries: usize,
    next_prune: Option<Instant>,
    budget: Option<(Governor, BudgetPartitionKey)>,
    bypass: bool,
    activity: GetattrActivity,
}

impl GetattrCache {
    pub(crate) fn set_budget(&mut self, governor: Governor, dataset: BudgetPartitionKey) {
        self.clear();
        self.bypass = governor.partition_limit(dataset, InodeState) == 0;
        self.budget = Some((governor, dataset));
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn activity(&self) -> GetattrActivity {
        self.activity
    }

    pub(crate) fn sample(&self) -> GetattrSample {
        // Count occupied slots, including expired replies awaiting removal.
        GetattrSample {
            activity: self.activity,
            entries: self.entries.len() as u64,
            table_bytes: self.entries.allocation_size() as u64,
        }
    }

    pub(crate) fn get(&mut self, ino: u64, now: Instant) -> Option<FuseAttrOut> {
        if self.bypass {
            return None;
        }
        if let Some(&(attr, expiry)) = self.entries.get(&ino) {
            if expiry > now {
                self.activity.hits = self.activity.hits.saturating_add(1);
                return Some(attr);
            }
            self.activity.expired_misses = self.activity.expired_misses.saturating_add(1);
            self.remove(&ino);
        }
        self.activity.misses = self.activity.misses.saturating_add(1);
        None
    }

    pub(crate) fn insert(&mut self, ino: u64, attr: FuseAttrOut, ttl: Duration, now: Instant) {
        if self.bypass || ttl.is_zero() {
            return;
        }
        let expiry = now + ttl;
        if self.next_prune.is_some_and(|at| at <= now) {
            let before = self.entries.len();
            self.entries.retain(|_, (_, expiry)| *expiry > now);
            if self.entries.len() != before {
                self.shrink_after_removal();
            }
            self.next_prune = Some(expiry);
        }
        if let Some(entry) = self.entries.get_mut(&ino) {
            *entry = (attr, expiry);
        } else {
            if !self.make_room() {
                self.activity.refused_fills = self.activity.refused_fills.saturating_add(1);
                return;
            }
            self.entries.insert(ino, (attr, expiry));
            self.peak_entries = self.peak_entries.max(self.entries.len());
        }
        self.activity.fills = self.activity.fills.saturating_add(1);
        // Sweep at most once per TTL on fills, never on a live hit.
        self.next_prune.get_or_insert(expiry);
    }

    fn make_room(&mut self) -> bool {
        let Some((governor, dataset)) = &self.budget else {
            return true;
        };
        if self.entries.capacity() > self.entries.len() {
            return true;
        }

        // The new table is private until funded. A refusal keeps the
        // old allocation, entries, and expiration times intact.
        let mut next = Entries::with_hasher(self.entries.hasher().clone());
        if next.try_reserve(self.entries.len() + 1).is_err() {
            return false;
        }
        let before = self.entries.allocation_size();
        let after = next.allocation_size();
        let growth = after.saturating_sub(before);
        if growth != 0 && governor.admit_for_partition(*dataset, InodeState, growth as u64).is_err() {
            return false;
        }
        next.extend(self.entries.drain());
        self.entries = next;
        self.release(before.saturating_sub(after));
        true
    }

    pub(crate) fn remove(&mut self, ino: &u64) {
        if self.entries.remove(ino).is_some() {
            self.shrink_after_removal();
        }
    }

    fn shrink_after_removal(&mut self) {
        let before = self.entries.allocation_size();
        let live = self.entries.len();
        if live == 0 {
            self.entries = Entries::default();
            self.peak_entries = 0;
        } else if live <= self.peak_entries / 4 {
            // Count removals across calls, not just within a TTL sweep.
            // Wait for a fourfold reduction to avoid resize churn.
            self.entries.shrink_to_fit();
            self.peak_entries = live;
        }
        self.release(before - self.entries.allocation_size());
    }

    fn release(&self, bytes: usize) {
        if bytes != 0 {
            if let Some((governor, dataset)) = &self.budget {
                governor.release_for_partition(*dataset, InodeState, bytes as u64);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        let bytes = self.entries.allocation_size();
        self.entries = Entries::default();
        self.peak_entries = 0;
        self.next_prune = None;
        self.release(bytes);
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn table_bytes(&self) -> u64 {
        self.entries.allocation_size() as u64
    }

    #[cfg(test)]
    pub(crate) fn table_size(&self) -> (usize, usize) {
        (self.entries.len(), self.entries.capacity())
    }
}

impl Drop for GetattrCache {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn getattr_refused_growth_keeps_table_and_expiry_releases_only_freed_storage() {
        let governor = Governor::mounted_read_cache();
        let dataset = [1; 16].into();
        let sibling = [2; 16].into();
        let cap = governor.partition_limit(dataset, InodeState);
        let used = |dataset| governor.partition_used(dataset, InodeState);
        let (now, ttl) = (Instant::now(), Duration::from_secs(1));
        let attr = FuseAttrOut::default();
        let mut cache = GetattrCache::default();
        cache.set_budget(governor.clone(), dataset);
        cache.insert(0, attr, Duration::ZERO, now);
        assert!(cache.is_empty());
        cache.insert(1, attr, ttl, now);
        let (_, capacity) = cache.table_size();
        let bytes = cache.table_bytes();
        let external = cap - bytes;
        governor.admit_for_partition(dataset, InodeState, external).unwrap();
        governor.admit_for_partition(sibling, InodeState, 256).unwrap();
        for ino in 2..=capacity as u64 {
            cache.insert(ino, attr, ttl, now);
        }
        let incoming = capacity as u64 + 1;
        cache.insert(incoming, attr, ttl, now);
        assert_eq!(cache.table_size(), (capacity, capacity));
        assert_eq!(cache.table_bytes(), bytes);
        assert_eq!(used(dataset), cap);
        assert_eq!(cache.get(1, now), Some(attr));
        assert!(cache.get(incoming, now).is_none());
        assert!(cache.get(1, now + ttl).is_none());
        assert_eq!(used(dataset), cap, "one expired entry did not free the table");
        cache.insert(incoming, attr, ttl, now + ttl);
        assert_eq!(cache.table_size().0, 1);
        assert_eq!(used(dataset), external + cache.table_bytes());
        let sample = cache.sample();
        assert_eq!((sample.entries, sample.table_bytes), (1, cache.table_bytes()));
        assert_eq!(sample.activity, GetattrActivity {
            hits: 1, misses: 2, expired_misses: 1, fills: capacity as u64 + 1, refused_fills: 1,
        });
        let full = GetattrActivity { hits: u64::MAX, ..Default::default() };
        assert_eq!(full.plus(sample.activity).hits, u64::MAX);
        cache.clear();
        let empty = cache.sample();
        assert_eq!((empty.entries, empty.table_bytes), (0, 0));
        assert_eq!(empty.activity, sample.activity);
        drop(cache);
        assert_eq!(used(dataset), external);
        assert_eq!(used(sibling), 256);
    }
}
