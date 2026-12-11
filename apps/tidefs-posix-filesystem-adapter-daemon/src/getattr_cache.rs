// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::workers_meta::FuseAttrOut;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tidefs_cache_core::{BudgetCategory::InodeState, BudgetPartitionKey, Governor};

/// A fixed weight for each cached daemon reply, including its table key.
/// Like inode ARC weights this is not a measurement of allocator RSS.
const WEIGHT: u64 = 256;

#[derive(Default)]
pub(crate) struct GetattrCache {
    entries: HashMap<u64, (FuseAttrOut, Instant)>,
    peak_entries: usize,
    next_prune: Option<Instant>,
    budget: Option<(Governor, BudgetPartitionKey)>,
    bypass: bool,
}

impl GetattrCache {
    pub(crate) fn set_budget(&mut self, governor: Governor, dataset: BudgetPartitionKey) {
        self.clear();
        self.bypass = governor.partition_limit(dataset, InodeState) < WEIGHT;
        self.budget = Some((governor, dataset));
    }

    pub(crate) fn get(&mut self, ino: u64, now: Instant) -> Option<FuseAttrOut> {
        let &(attr, expiry) = self.entries.get(&ino)?;
        if expiry > now {
            return Some(attr);
        }
        self.remove(&ino);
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
            self.release_removed(before - self.entries.len());
            self.next_prune = Some(expiry);
        }
        if let Some(entry) = self.entries.get_mut(&ino) {
            *entry = (attr, expiry);
        } else {
            if let Some((governor, dataset)) = &self.budget {
                if governor.admit_for_partition(*dataset, InodeState, WEIGHT).is_err() {
                    return;
                }
            }
            self.entries.insert(ino, (attr, expiry));
            self.peak_entries = self.peak_entries.max(self.entries.len());
        }
        // Sweep at most once per TTL on fills, never on a live hit.
        self.next_prune.get_or_insert(expiry);
    }

    pub(crate) fn remove(&mut self, ino: &u64) {
        if self.entries.remove(ino).is_some() {
            self.release_removed(1);
        }
    }

    fn release_removed(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        let live = self.entries.len();
        if live == 0 {
            self.entries = HashMap::new();
            self.peak_entries = 0;
        } else if live <= self.peak_entries / 4 {
            // Count removals across calls, not just within a TTL sweep.
            // Wait for a fourfold reduction to avoid resize churn.
            self.entries.shrink_to_fit();
            self.peak_entries = live;
        }
        self.release(count);
    }

    fn release(&self, count: usize) {
        if count != 0 {
            if let Some((governor, dataset)) = &self.budget {
                governor.release_for_partition(*dataset, InodeState, count as u64 * WEIGHT);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        let count = std::mem::take(&mut self.entries).len();
        self.peak_entries = 0;
        self.next_prune = None;
        self.release(count);
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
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
    fn getattr_expiry_clears_own_weight_not_the_inode_or_neighbor() {
        let governor = Governor::mounted_read_cache();
        let key = [1; 16].into();
        let sibling = [2; 16].into();
        let cap = governor.partition_limit(key, InodeState);
        governor.admit_for_partition(key, InodeState, cap - 2 * WEIGHT).unwrap();
        governor.admit_for_partition(sibling, InodeState, WEIGHT).unwrap();
        let used = |dataset| governor.partition_pressure_state(dataset, InodeState).used;
        let (now, ttl) = (Instant::now(), Duration::from_secs(1));
        let attr = FuseAttrOut::default();
        let mut cache = GetattrCache::default();
        cache.set_budget(governor.clone(), key);
        cache.insert(0, attr, Duration::ZERO, now);
        assert!(cache.is_empty());
        cache.insert(1, attr, ttl, now);
        cache.insert(2, attr, ttl, now);
        cache.insert(1, attr, ttl, now);
        cache.insert(3, attr, ttl, now);
        assert_eq!(used(key), cap);
        assert_eq!(cache.get(1, now), Some(attr));
        assert!(cache.get(3, now).is_none());
        assert!(cache.get(1, now + ttl).is_none());
        assert_eq!(used(key), cap - WEIGHT);
        cache.insert(3, attr, ttl, now + ttl);
        assert_eq!(used(key), cap - WEIGHT);
        assert_eq!(cache.entries.len(), 1);
        cache.remove(&2);
        assert_eq!(used(key), cap - WEIGHT);
        drop(cache);
        assert_eq!(used(key), cap - 2 * WEIGHT);
        assert_eq!(used(sibling), WEIGHT);
    }
}
