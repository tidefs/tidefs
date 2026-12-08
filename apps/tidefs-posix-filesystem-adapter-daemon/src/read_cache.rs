// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! ## Authority Classification (per docs/cache-authority-model.md)
//!
//! This is a **Derived** daemon-local whole-file LRU over authoritative
//! filesystem content. It remains a separate dispatch path from
//! `tidefs-cache-core::PageCache`; removing the local filesystem's former
//! whole-file cache does not implicitly route adapter reads through cache-core.
//! It must not grow dirty-data ownership or page-level authority.
//!
use std::{
    collections::{HashMap, VecDeque},
    fmt,
};
use tidefs_cache_core::{BudgetCategory, BudgetPartitionKey, Governor};

/// Default byte limit for the FUSE read cache (64 MiB).
///
/// The byte limit bounds total cached data independently of the entry-count
/// limit.  A 256-entry cache of 100 MB files could otherwise retain about
/// 25 GB and risk OOM.
pub const DEFAULT_READ_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Bounded non-authoritative LRU read cache keyed by inode ID.
///
/// The cache stores complete file contents for recently read inodes.
/// Writes, truncates, and other content-modifying operations invalidate
/// the corresponding cache entries via `invalidate`.
///
/// The cache enforces a byte-size limit (`max_bytes`) on total cached data,
/// evicting LRU entries when necessary.  An individual entry larger than the
/// byte limit is not cached at all — it would displace all other entries.
///
/// The cache is non-authoritative: the backing filesystem is the source of
/// truth.  Cache entries only accelerate repeated reads.
#[derive(Debug)]
pub struct ReadCache {
    data: HashMap<u64, ReadCacheEntry>,
    order: VecDeque<u64>,
    bound: usize,
    max_bytes: usize,
    current_bytes: usize,
    budget: Option<ReadCacheBudget>,
}

struct ReadCacheBudget(Governor, BudgetPartitionKey);

impl fmt::Debug for ReadCacheBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ReadCacheBudget").field(&self.1).finish()
    }
}

#[derive(Debug)]
struct ReadCacheEntry {
    bytes: Box<[u8]>,
    generation: u64,
}

impl ReadCache {
    /// Cache authority classification per docs/cache-authority-model.md.
    /// This derived daemon-local cache is not dispatched through cache-core.
    pub const CACHE_AUTHORITY_CLASS: &str = "Derived";
    /// Return the cache authority classification at runtime.
    pub fn cache_authority_class(&self) -> &'static str {
        Self::CACHE_AUTHORITY_CLASS
    }

    /// Create a new read cache with the given entry-count bound and byte limit.
    pub fn with_byte_limit(bound: usize, max_bytes: usize) -> Self {
        Self {
            data: HashMap::new(),
            order: VecDeque::new(),
            bound,
            max_bytes,
            current_bytes: 0,
            budget: None,
        }
    }

    pub(crate) fn set_budget(&mut self, governor: Governor, dataset: BudgetPartitionKey) {
        self.clear();
        let limit = governor.partition_limit(dataset, BudgetCategory::DataCache);
        self.max_bytes = self.max_bytes.min(usize::try_from(limit).unwrap_or(usize::MAX));
        self.budget = Some(ReadCacheBudget(governor, dataset));
    }

    fn release(&self, bytes: usize) {
        if bytes != 0 {
            if let Some(ReadCacheBudget(governor, dataset)) = &self.budget {
                governor.release_for_partition(*dataset, BudgetCategory::DataCache, bytes as u64);
            }
        }
    }

    /// Convenience constructor: entry-count bound with the default byte limit.
    pub fn new(bound: usize) -> Self {
        Self::with_byte_limit(bound, DEFAULT_READ_CACHE_MAX_BYTES)
    }

    /// Total bytes currently stored in the cache.
    #[allow(dead_code)]
    pub fn used_bytes(&self) -> usize {
        self.current_bytes
    }

    /// Whether an entry of `len` bytes can be admitted without bypass.
    pub fn can_admit_len(&self, len: usize) -> bool {
        self.max_bytes != 0 && len <= self.max_bytes
    }

    /// Look up cached data for `ino`. Returns `None` on miss.
    /// On hit, promotes the entry to the back of the LRU queue.
    #[allow(dead_code)]
    pub fn get(&mut self, ino: u64) -> Option<&[u8]> {
        if self.data.contains_key(&ino) {
            self.order.retain(|&i| i != ino);
            self.order.push_back(ino);
            self.data.get(&ino).map(|entry| entry.bytes.as_ref())
        } else {
            None
        }
    }

    /// Look up a byte range from the cache. Returns the sub-slice on full
    /// coverage hit; returns `None` on partial coverage or miss.
    ///
    /// This enables page-cache fill-on-miss semantics: the cache stores the
    /// file contents known at the last fill, and `get_range` serves only
    /// when the requested range is fully contained in the cached data.
    pub fn get_range(
        &self,
        ino: u64,
        offset: u64,
        size: u32,
        minimum_generation: u64,
    ) -> Option<Vec<u8>> {
        let entry = self.data.get(&ino)?;
        if entry.generation < minimum_generation {
            return None;
        }
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(size as usize)?;
        entry.bytes.get(start..end).map(<[u8]>::to_vec)
    }

    /// Insert `data` for `ino` into the cache.  Enforces both entry-count
    /// and byte-size limits.
    ///
    /// If the data is larger than `max_bytes`, it is not cached — caching it
    /// would force all other entries out, rendering the cache useless for
    /// normal-sized files.
    ///
    /// Otherwise, LRU entries are evicted until both the entry-count bound
    /// and `max_bytes` are satisfied.
    pub fn insert(&mut self, ino: u64, data: impl AsRef<[u8]>, generation: u64) {
        let data = data.as_ref();
        let entry_len = data.len();
        if self.bound == 0 || !self.can_admit_len(entry_len) {
            return;
        }
        if self.remove(ino) {
            self.order.retain(|&i| i != ino);
        }
        while self.data.len() >= self.bound || self.current_bytes > self.max_bytes - entry_len {
            let evicted = self.order.pop_front().expect("occupied cache has an eviction candidate");
            self.remove(evicted);
        }
        // A pool-full miss never evicts another dataset's bytes. Do not copy
        // the reply into cache memory until the space has been charged.
        if let Some(ReadCacheBudget(governor, dataset)) = &self.budget {
            if governor
                .admit_for_partition(*dataset, BudgetCategory::DataCache, entry_len as u64)
                .is_err()
            {
                return;
            }
        }

        self.data.insert(
            ino,
            ReadCacheEntry {
                bytes: data.into(),
                generation,
            },
        );
        self.current_bytes += entry_len;
        self.order.push_back(ino);
    }

    /// Remove a cached entry. Safe to call even if `ino` is not cached.
    pub fn invalidate(&mut self, ino: u64) {
        if self.remove(ino) {
            self.order.retain(|&i| i != ino);
        }
    }

    fn remove(&mut self, ino: u64) -> bool {
        let Some(removed) = self.data.remove(&ino) else {
            return false;
        };
        let bytes = removed.bytes.len();
        drop(removed);
        self.current_bytes -= bytes;
        self.release(bytes);
        true
    }

    /// Remove every derived whole-file entry after a dataset generation
    /// replacement such as snapshot rollback.
    pub fn clear(&mut self) {
        self.data.clear();
        self.order.clear();
        let bytes = std::mem::take(&mut self.current_bytes);
        self.release(bytes);
    }

    /// Return the inode ids represented by the current derived cache.
    #[must_use]
    pub fn inode_ids(&self) -> Vec<u64> {
        self.data.keys().copied().collect()
    }
}

impl Drop for ReadCache {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_budget_releases_evictions_invalidation_and_last_mount_handle() {
        use tidefs_cache_core::GovernorConfig;
        let budget = Governor::new(GovernorConfig {
            total_budget_bytes: 12,
            data_cache_fraction: 1.0,
            meta_cache_fraction: 0.0,
            dirty_bytes_fraction: 0.0,
            inode_state_fraction: 0.0,
            cluster_queues_fraction: 0.0,
            misc_fraction: 0.0,
            auto_tune: false,
        })
        .unwrap();
        let open = |id| {
            let mut r = ReadCache::new(4);
            r.set_budget(budget.clone(), [id; 16].into());
            r
        };
        let (mut a, mut b, mut c) = (open(1), open(2), open(3));
        a.insert(1, b"123456", 3);
        a.insert(2, b"654321", 4);
        assert_eq!(a.get_range(2, 0, 6, 4), Some(b"654321".to_vec()));
        assert!(a.get(1).is_none());
        b.insert(2, b"bbbbbb", 4);
        c.insert(2, b"cccccc", 4);
        assert!(c.get(2).is_none());
        assert_eq!(budget.total_used(), 12);
        drop(a);
        assert_eq!(budget.total_used(), 6);
        c.insert(2, b"cccccc", 4);
        assert_eq!(c.get_range(2, 0, 6, 4), Some(b"cccccc".to_vec()));
        c.invalidate(2);
        assert_eq!(budget.total_used(), 6);
        assert_eq!(b.get_range(2, 0, 6, 4), Some(b"bbbbbb".to_vec()));
        b.clear();
        assert_eq!(budget.total_used(), 0);
    }

    #[test]
    fn insert_and_get() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"hello".to_vec(), 0);
        assert_eq!(cache.get(1), Some(b"hello".as_slice()));
        assert_eq!(cache.used_bytes(), 5);
    }

    #[test]
    fn miss_returns_none() {
        let mut cache = ReadCache::new(4);
        assert_eq!(cache.get(99), None);
    }

    #[test]
    fn evicts_lru_on_entry_capacity() {
        let mut cache = ReadCache::new(2);
        cache.insert(1, b"a".to_vec(), 0);
        cache.insert(2, b"b".to_vec(), 0);
        cache.get(1);
        cache.insert(3, b"c".to_vec(), 0);
        assert_eq!(cache.get(2), None);
        assert_eq!(cache.get(1), Some(b"a".as_slice()));
        assert_eq!(cache.get(3), Some(b"c".as_slice()));
    }

    #[test]
    fn invalidate_removes_entry_and_tracks_bytes() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"data".to_vec(), 0);
        assert_eq!(cache.used_bytes(), 4);
        cache.invalidate(1);
        assert_eq!(cache.get(1), None);
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn invalidate_nonexistent_is_noop() {
        let mut cache = ReadCache::new(4);
        cache.invalidate(99);
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn clear_removes_every_dataset_generation_entry() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"old-one".to_vec(), 0);
        cache.insert(2, b"old-two".to_vec(), 0);
        assert_eq!(cache.inode_ids().len(), 2);

        cache.clear();

        assert!(cache.inode_ids().is_empty());
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(cache.get(1), None);
        assert_eq!(cache.get(2), None);
    }

    #[test]
    fn update_existing_replaces_value() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"old".to_vec(), 0);
        cache.insert(1, b"new".to_vec(), 0);
        assert_eq!(cache.get(1), Some(b"new".as_slice()));
        assert_eq!(cache.used_bytes(), 3);
    }

    #[test]
    fn lru_order_respected_under_churn() {
        let mut cache = ReadCache::new(3);
        cache.insert(1, b"1".to_vec(), 0);
        cache.insert(2, b"2".to_vec(), 0);
        cache.insert(3, b"3".to_vec(), 0);
        cache.get(1);
        cache.get(2);
        cache.insert(4, b"4".to_vec(), 0);
        assert_eq!(cache.get(3), None);
        assert!(cache.get(1).is_some());
        assert!(cache.get(2).is_some());
        assert!(cache.get(4).is_some());
    }

    #[test]
    fn byte_limit_evicts_lru_entries() {
        let mut cache = ReadCache::with_byte_limit(10, 30);
        cache.insert(1, vec![0u8; 10], 0);
        cache.insert(2, vec![0u8; 10], 0);
        cache.insert(3, vec![0u8; 10], 0);
        assert_eq!(cache.used_bytes(), 30);

        cache.insert(4, vec![0u8; 10], 0);
        assert_eq!(
            cache.get(1),
            None,
            "LRU entry should be evicted for byte space"
        );
        assert!(cache.get(4).is_some());
        assert_eq!(cache.used_bytes(), 30);
    }

    #[test]
    fn oversized_entry_bypasses_cache() {
        let mut cache = ReadCache::with_byte_limit(10, 10);
        cache.insert(1, vec![0u8; 20], 0);
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(cache.get(1), None);

        cache.insert(2, vec![0u8; 5], 0);
        assert_eq!(cache.used_bytes(), 5);
        assert!(cache.get(2).is_some());
    }

    #[test]
    fn can_admit_len_matches_byte_limit() {
        let cache = ReadCache::with_byte_limit(10, 10);
        assert!(cache.can_admit_len(10));
        assert!(!cache.can_admit_len(11));
    }

    #[test]
    fn byte_eviction_evicts_multiple_for_large_entry() {
        let mut cache = ReadCache::with_byte_limit(10, 20);
        cache.insert(1, vec![0u8; 8], 0);
        cache.insert(2, vec![0u8; 8], 0);
        assert_eq!(cache.used_bytes(), 16);

        // 14-byte entry: after evicting one 8-byte entry, 8+14=22>20,
        // so both must go
        cache.insert(3, vec![0u8; 14], 0);
        assert_eq!(cache.get(1), None);
        assert_eq!(cache.get(2), None);
        assert!(cache.get(3).is_some());
        assert_eq!(cache.used_bytes(), 14);
    }

    #[test]
    fn byte_limit_with_no_entries_is_noop() {
        let mut cache = ReadCache::with_byte_limit(10, 0);
        cache.insert(1, vec![0u8; 1], 0);
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(cache.get(1), None);
    }

    #[test]
    fn used_bytes_correct_after_eviction_and_replace() {
        let mut cache = ReadCache::with_byte_limit(10, 50);
        cache.insert(1, vec![0u8; 20], 0);
        assert_eq!(cache.used_bytes(), 20);
        cache.insert(1, vec![0u8; 30], 0);
        assert_eq!(cache.used_bytes(), 30);
        cache.invalidate(1);
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn eviction_replaces_bytes_and_their_generation_together() {
        let mut cache = ReadCache::new(1);
        cache.insert(1, b"old".to_vec(), 8);
        assert_eq!(cache.get_range(1, 0, 3, 8), Some(b"old".to_vec()));
        assert_eq!(cache.get_range(1, 0, 3, 9), None);
        cache.insert(2, b"new".to_vec(), 9);
        assert_eq!(cache.get_range(1, 0, 3, 0), None);
        cache.insert(1, b"old".to_vec(), 8);
        assert_eq!(cache.get_range(1, 0, 3, 9), None);
    }

    #[test]
    fn get_range_full_hit() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"hello world".to_vec(), 0);
        assert_eq!(cache.get_range(1, 0, 5, 0), Some(b"hello".to_vec()));
        assert_eq!(cache.get_range(1, 6, 5, 0), Some(b"world".to_vec()));
    }

    #[test]
    fn get_range_partial_coverage_returns_none() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"short".to_vec(), 0);
        // Request extends beyond cached data
        assert_eq!(cache.get_range(1, 0, 10, 0), None);
    }

    #[test]
    fn get_range_offset_past_length_is_partial() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"data".to_vec(), 0);
        // Offset 2 + size 4 = 6 > 4
        assert_eq!(cache.get_range(1, 2, 4, 0), None);
    }

    #[test]
    fn get_range_exact_length_hit() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"exact".to_vec(), 0);
        assert_eq!(cache.get_range(1, 0, 5, 0), Some(b"exact".to_vec()));
    }

    #[test]
    fn get_range_miss_returns_none() {
        let cache = ReadCache::new(4);
        assert_eq!(cache.get_range(99, 0, 5, 0), None);
    }

    #[test]
    fn default_constructor_uses_default_byte_limit() {
        let cache = ReadCache::new(256);
        assert_eq!(cache.max_bytes, DEFAULT_READ_CACHE_MAX_BYTES);
        assert_eq!(cache.used_bytes(), 0);
    }
}
