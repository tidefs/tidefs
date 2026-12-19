// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! ## Authority Classification (per docs/cache-authority-model.md)
//!
//! This inode cache is **Authoritative** for inode metadata caching.  It is a
//! specialized ARC cache for inode records and directory content, not a
//! general-purpose data cache.  It does not hold dirty data.  The canonical
//! cache authority table is at `docs/cache-authority-model.md`.
//!
use crate::directory_table::DirectoryTable;
use hashbrown::HashMap;
#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::{hash_map::RandomState, VecDeque};

use tidefs_cache_core::{
    budget_category_for_cache_level, BudgetCategory, BudgetPartitionKey, CacheBudgetLevel, Governor,
};
use tidefs_types_vfs_core::InodeId;

use tidefs_types_cache_lattice_core::{
    CacheClass, CacheLatticeReport, DirtyStateClass, MemoryDomain, ReserveGuardClass,
};

use crate::types::*;

// ── ARC: Adaptive Replacement Cache for inode metadata ─────────────────────
//
// Weight-aware ARC applied to CachedInode entries keyed by InodeId. Provides
// lazy on-demand metadata loading: the filesystem
// can avoid eagerly loading all inode records at mount time and instead
// cache them as they are accessed.  Directory content is cached alongside
// the inode record so that path lookups can resolve from cache without
// a second store read.  Weight-aware: capacity measured in bytes, ghost
// lists carry eviction weights, adaptive p balances by weight.
//
// Four lanes in MRU-to-LRU order:
//   T1  – resident entries accessed exactly once recently
//   T2  – resident entries accessed at least twice recently
//   B1  – ghost (inode_id, weight) for entries evicted from T1
//   B2  – ghost (inode_id, weight) for entries evicted from T2

/// A cached inode entry: the inode record and optionally its directory listing.
#[derive(Debug)]
pub(crate) struct CachedInode {
    pub inode: InodeRecord,
    pub directory: Option<DirectoryTable>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResidentLane {
    T1,
    T2,
}

// A slot stores a one-based cell index and is reused only after unlinking.
type Slot = std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug)]
struct Recency {
    lane: ResidentLane,
    newer: Option<Slot>,
    older: Option<Slot>,
}

#[derive(Debug, Default)]
struct Ends {
    newest: Option<Slot>,
    oldest: Option<Slot>,
    len: usize,
}

#[derive(Debug)]
struct ArcEntry {
    inode: InodeId,
    cached: CachedInode,
    recency: Recency,
    weight: u64,
    dirty_state: DirtyStateClass,
    reserve_guard: ReserveGuardClass,
}

#[derive(Debug)]
enum Cell {
    Used(ArcEntry),
    Free(Option<Slot>),
}

// Keep inode payloads dense rather than putting them in sparsely used hash
// buckets. Tiny caches avoid index allocation. Once indexed, even churn below
// the cutoff uses the index. Hits only update links; they never move payloads.
#[derive(Debug, Default)]
struct Residents {
    cells: Vec<Cell>,
    index: InodeIndex,
    free: Option<Slot>,
    lanes: [Ends; 2],
    recent_bytes: u64,
}

type InodeIndex = HashMap<InodeId, Slot, RandomState>;

struct ResidentRefill {
    cells: Option<Vec<Cell>>,
    index: Option<InodeIndex>,
    bytes: u64,
}

impl Residents {
    const LINEAR_LIMIT: usize = 8;

    fn ends(&self, lane: ResidentLane) -> &Ends {
        &self.lanes[lane as usize]
    }

    fn find(&self, inode: InodeId) -> Option<Slot> {
        if self.index.capacity() != 0 {
            return self.index.get(&inode).copied();
        }
        self.cells
            .iter()
            .enumerate()
            .find_map(|(i, cell)| match cell {
                Cell::Used(e) if e.inode == inode => Slot::new(i + 1),
                _ => None,
            })
    }

    fn entry(&self, slot: Slot) -> &ArcEntry {
        match &self.cells[slot.get() - 1] {
            Cell::Used(entry) => entry,
            Cell::Free(_) => unreachable!("linked slot must be in use"),
        }
    }

    fn entry_mut(&mut self, slot: Slot) -> &mut ArcEntry {
        match &mut self.cells[slot.get() - 1] {
            Cell::Used(entry) => entry,
            Cell::Free(_) => unreachable!("linked slot must be in use"),
        }
    }

    fn unlink(&mut self, recency: Recency, weight: u64) {
        if recency.lane == ResidentLane::T1 {
            self.recent_bytes -= weight;
        }
        if let Some(newer) = recency.newer {
            self.entry_mut(newer).recency.older = recency.older;
        } else {
            self.lanes[recency.lane as usize].newest = recency.older;
        }
        if let Some(older) = recency.older {
            self.entry_mut(older).recency.newer = recency.newer;
        } else {
            self.lanes[recency.lane as usize].oldest = recency.newer;
        }
        self.lanes[recency.lane as usize].len -= 1;
    }

    fn link_newest(&mut self, slot: Slot, lane: ResidentLane) {
        if lane == ResidentLane::T1 {
            self.recent_bytes += self.entry(slot).weight;
        }
        let ends = &mut self.lanes[lane as usize];
        let older = ends.newest.replace(slot);
        if older.is_none() {
            ends.oldest = Some(slot);
        }
        ends.len += 1;
        if let Some(older) = older {
            self.entry_mut(older).recency.newer = Some(slot);
        }
        self.entry_mut(slot).recency = Recency {
            lane,
            newer: None,
            older,
        };
    }

    fn move_to_newest(&mut self, slot: Slot, prev: Recency, lane: ResidentLane) {
        if prev.lane != lane || prev.newer.is_some() {
            self.unlink(prev, self.entry(slot).weight);
            self.link_newest(slot, lane);
        }
    }

    fn bytes(&self) -> u64 {
        resident_backing_bytes(self.cells.capacity(), &self.index)
    }

    fn prepare_refill(
        &self,
        current: usize,
        victims: usize,
        limit: usize,
    ) -> Option<ResidentRefill> {
        let adds_cell = self.free.is_none() && victims == 0;
        let final_slots = self.cells.len() + usize::from(adds_cell);
        let cells = if self.cells.capacity() < final_slots {
            let mut cells = Vec::new();
            let reserve = self
                .cells
                .len()
                .saturating_mul(4)
                .max(4)
                .min(limit.max(final_slots));
            cells.try_reserve_exact(reserve).ok()?;
            Some(cells)
        } else {
            None
        };
        let final_count = current - victims + 1;
        let index = if final_slots > Self::LINEAR_LIMIT && self.index.capacity() <= current {
            // Tombstones may require rehashing even when a victim leaves.
            // A private replacement guarantees room without mutating either lane.
            let mut index = InodeIndex::with_hasher(self.index.hasher().clone());
            let reserve = current
                .saturating_mul(4)
                .max(24)
                .min(limit)
                .max(final_count);
            index.try_reserve(reserve).ok()?;
            Some(index)
        } else {
            None
        };
        let bytes = resident_backing_bytes(
            cells.as_ref().unwrap_or(&self.cells).capacity(),
            index.as_ref().unwrap_or(&self.index),
        );
        Some(ResidentRefill {
            cells,
            index,
            bytes,
        })
    }

    fn install_refill(&mut self, refill: ResidentRefill) {
        if let Some(mut cells) = refill.cells {
            cells.append(&mut self.cells);
            self.cells = cells;
        }
        if let Some(mut index) = refill.index {
            for (i, cell) in self.cells.iter().enumerate() {
                if let Cell::Used(entry) = cell {
                    index.insert(entry.inode, Slot::new(i + 1).expect("nonzero slot"));
                }
            }
            self.index = index;
        }
    }

    fn insert_new(&mut self, inode: InodeId, cached: CachedInode, weight: u64, lane: ResidentLane) {
        let cell = Cell::Used(ArcEntry {
            inode,
            cached,
            weight,
            recency: Recency {
                lane,
                newer: None,
                older: None,
            },
            dirty_state: DirtyStateClass::Clean,
            reserve_guard: ReserveGuardClass::Soft,
        });
        let slot = if let Some(slot) = self.free {
            let Cell::Free(next) = std::mem::replace(&mut self.cells[slot.get() - 1], cell) else {
                unreachable!("free slot must not be linked");
            };
            self.free = next;
            slot
        } else {
            let len = self.cells.len();
            assert!(len < self.cells.capacity(), "resident cell not funded");
            self.cells.push(cell);
            Slot::new(len + 1).expect("new slot is nonzero")
        };
        if self.index.capacity() != 0 {
            assert!(
                self.index.len() < self.index.capacity(),
                "inode index not funded"
            );
            self.index.insert(inode, slot);
        }
        self.link_newest(slot, lane);
    }

    fn remove(&mut self, slot: Slot) -> ArcEntry {
        let Cell::Used(entry) =
            std::mem::replace(&mut self.cells[slot.get() - 1], Cell::Free(self.free))
        else {
            unreachable!("removed slot must be in use");
        };
        self.unlink(entry.recency, entry.weight);
        self.index.remove(&entry.inode);
        self.free = Some(slot);
        entry
    }
}

fn resident_backing_bytes(slot_capacity: usize, index: &InodeIndex) -> u64 {
    (slot_capacity * size_of::<Cell>() + index.allocation_size()) as u64
}

#[derive(Debug)]
struct Ghosts {
    entries: VecDeque<(InodeId, u64)>,
    // Historical weight tunes ARC. Only the buffer itself spends RAM credit.
    weight: u64,
}

impl Ghosts {
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            weight: 0,
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn buffer_bytes(&self) -> u64 {
        (self.entries.capacity() * size_of::<(InodeId, u64)>()) as u64
    }

    fn remember(&mut self, inode: InodeId, weight: u64, admit: impl FnOnce(u64) -> bool) {
        if self.len() == self.entries.capacity() {
            let mut next = VecDeque::new();
            // Measure the actual capacity before making the allocation resident.
            if next.try_reserve_exact((2 * self.len()).max(4)).is_err() {
                return;
            }
            let bytes = (next.capacity() * size_of::<(InodeId, u64)>()) as u64;
            if !admit(bytes - self.buffer_bytes()) {
                return;
            }
            next.append(&mut self.entries);
            self.entries = next;
        }
        self.entries.push_front((inode, weight));
        self.weight += weight;
    }

    fn release_if_empty(&mut self) -> u64 {
        if !self.entries.is_empty() {
            return 0;
        }
        let bytes = self.buffer_bytes();
        self.entries = VecDeque::new();
        bytes
    }

    fn pop_oldest(&mut self) {
        if let Some((_, weight)) = self.entries.pop_back() {
            self.weight -= weight;
        }
    }

    fn take_hit(&mut self, inode: InodeId) -> Option<u64> {
        let index = self.entries.iter().position(|(id, _)| *id == inode)?;
        let (_, weight) = self.entries.remove(index)?;
        self.weight -= weight;
        Some(weight)
    }

    fn forget(&mut self, inode: InodeId) {
        self.entries.retain(|(id, weight)| {
            if *id != inode {
                return true;
            }
            self.weight -= *weight;
            false
        });
    }

    fn clear(&mut self) -> u64 {
        self.entries.clear();
        self.weight = 0;
        self.release_if_empty()
    }
}

/// Record weights and replacement preference of one attached dataset.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct InodeArcBalance {
    t1_bytes: u64,
    t2_bytes: u64,
    t1_target_bytes: u64,
}

impl std::fmt::Display for InodeArcBalance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "t1_bytes={} t2_bytes={} t1_target_bytes={}",
            self.t1_bytes, self.t2_bytes, self.t1_target_bytes
        )
    }
}

/// Current inode ARC contents. Ghosts keep keys and weights, not records.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct InodeArcResidency {
    t1_entries: usize,
    t2_entries: usize,
    b1_entries: usize,
    b2_entries: usize,
    t1_bytes: u64,
    t2_bytes: u64,
    record_bytes: u64,
    table_bytes: u64,
    history_bytes: u64,
    refusal_history_bytes: u64,
}

impl InodeArcResidency {
    pub(crate) fn include(&mut self, cache: &InodeCache) -> InodeArcBalance {
        let balance = InodeArcBalance {
            t1_bytes: cache.resident.recent_bytes,
            t2_bytes: cache.resident_bytes - cache.resident.recent_bytes,
            t1_target_bytes: cache.adaptive_p,
        };
        self.t1_bytes += balance.t1_bytes;
        self.t2_bytes += balance.t2_bytes;
        self.t1_entries += cache.resident.ends(ResidentLane::T1).len;
        self.t2_entries += cache.resident.ends(ResidentLane::T2).len;
        self.b1_entries += cache.b1.len();
        self.b2_entries += cache.b2.len();
        self.record_bytes += cache.resident_bytes;
        self.table_bytes += cache.resident.bytes();
        self.history_bytes += cache.b1.buffer_bytes() + cache.b2.buffer_bytes();
        self.refusal_history_bytes += cache.reuse_hints.bytes();
        balance
    }
}

impl std::fmt::Display for InodeArcResidency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "t1_entries={} t2_entries={} b1_entries={} b2_entries={} \
             t1_bytes={} t2_bytes={} record_bytes={} table_bytes={} history_bytes={} refusal_history_bytes={}",
            self.t1_entries, self.t2_entries, self.b1_entries, self.b2_entries,
            self.t1_bytes, self.t2_bytes, self.record_bytes, self.table_bytes, self.history_bytes,
            self.refusal_history_bytes
        )
    }
}

/// Pool-wide inode ARC probes. History signals are misses, not hits.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct InodeArcActivity {
    hits: u64,
    misses: u64,
    t1_hits: u64,
    t2_hits: u64,
    b1_hits: u64,
    b2_hits: u64,
    insertions: u64,
    evictions: u64,
    budget_refusals: u64,
    pressure_replacements: u64,
}

impl InodeArcActivity {
    // Read the existing counters only at status or detach, not on lookups.
    pub(crate) fn include(&mut self, cache: &InodeCache) {
        self.hits = self.hits.saturating_add(cache.hits);
        self.misses = self.misses.saturating_add(cache.misses);
        self.t1_hits = self.t1_hits.saturating_add(cache.t1_hits);
        self.t2_hits = self.t2_hits.saturating_add(cache.t2_hits);
        self.b1_hits = self.b1_hits.saturating_add(cache.b1_hits);
        self.b2_hits = self.b2_hits.saturating_add(cache.b2_hits);
        self.insertions = self.insertions.saturating_add(cache.insertions);
        self.evictions = self.evictions.saturating_add(cache.evictions);
        self.budget_refusals = self.budget_refusals.saturating_add(cache.admission_rejected_budget);
        self.pressure_replacements = self.pressure_replacements.saturating_add(cache.pressure_replacements);
    }
}

impl std::fmt::Display for InodeArcActivity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "hits={} misses={} t1_hits={} t2_hits={} b1_hits={} b2_hits={} \
             insertions={} evictions={} budget_refusals={} pressure_replacements={}",
            self.hits, self.misses, self.t1_hits, self.t2_hits, self.b1_hits, self.b2_hits,
            self.insertions, self.evictions, self.budget_refusals, self.pressure_replacements
        )
    }
}

/// Which miss can supply evidence for a refusal-driven exchange.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InodeRefillProbe {
    General,
    Lookup,
    Stat,
    Xattr,
}

impl InodeRefillProbe {
    const fn mask(self) -> u8 {
        match self {
            Self::Lookup => 0,
            Self::Stat => 1,
            Self::Xattr => 2,
            Self::General => 3,
        }
    }
}

// A zero mask marks an empty entry; it does not reserve an inode ID.
#[derive(Clone, Copy, Debug)]
struct Refusal {
    inode: InodeId,
    mask: u8,
}

impl Default for Refusal {
    fn default() -> Self {
        Self { inode: InodeId::new(0), mask: 0 }
    }
}

const REFUSAL_BUCKETS: usize = 64;

// Four exact keys per bucket, newest first. Hints authorize a search,
// not a fill. The inline bucket is also the no-credit fallback.
#[derive(Debug, Default)]
struct ReuseHints {
    inline: [Refusal; 4],
    buckets: Vec<[Refusal; 4]>,
}

impl ReuseHints {
    fn bucket(inode: InodeId) -> usize {
        // Take high bits after multiplication so adjacent inode IDs spread
        // across buckets. Collisions can only discard refusal evidence.
        (inode.get().wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) as usize
    }

    fn bytes(&self) -> u64 {
        (self.buckets.capacity() * size_of::<[Refusal; 4]>()) as u64
    }

    fn entries(&mut self, inode: InodeId) -> &mut [Refusal; 4] {
        if self.buckets.is_empty() {
            &mut self.inline
        } else {
            &mut self.buckets[Self::bucket(inode)]
        }
    }

    fn remember(&mut self, inode: InodeId, probe: InodeRefillProbe) -> bool {
        let mask = probe.mask();
        if mask == 0 {
            return false;
        }
        let entries = self.entries(inode);
        let prior = entries.iter().position(|entry| entry.mask != 0 && entry.inode == inode);
        let index = prior.unwrap_or(entries.len() - 1);
        let seen = prior.map_or(0, |i| entries[i].mask);
        entries.copy_within(..index, 1);
        entries[0] = Refusal { inode, mask: seen | mask };
        seen & mask != 0
    }

    fn forget(&mut self, inode: InodeId) {
        let entries = self.entries(inode);
        if let Some(index) = entries.iter().position(|entry| entry.mask != 0 && entry.inode == inode) {
            entries[index..].rotate_left(1);
            entries[3] = Refusal::default();
        }
    }
}

#[derive(Debug)]
pub(crate) struct InodeCache {
    policy: InodeCachePolicy,
    resident: Residents,
    b1: Ghosts,
    b2: Ghosts,
    adaptive_p: u64,
    resident_bytes: u64,
    // A previous refused fill or a lookup in either eviction history.
    reuse_hints: ReuseHints,
    tried_refusal_history: bool,
    hits: u64,
    misses: u64,
    insertions: u64,
    evictions: u64,
    invalidations: u64,
    admission_bypasses: u64,
    t1_hits: u64,
    t2_hits: u64,
    b1_hits: u64,
    b2_hits: u64,
    evictions_from_t1: u64,
    evictions_from_t2: u64,
    admission_rejected_budget: u64,
    pressure_replacements: u64,
    admission_rejected_reserve: u64,
    admission_rejected_dirty_state: u64,
    poisoned_on_validate: u64,
    budget: Option<(Governor, BudgetPartitionKey)>,
}

/// One unlinked resident. The former cache charge covers the entry until
/// its owner-independent disposal. This value must not be dropped while
/// the Pool owner is borrowed.
#[cfg(all(test, target_os = "linux"))]
pub(crate) struct DisplacedCachedInode {
    cached: Option<CachedInode>,
    charge: Option<(Governor, BudgetPartitionKey, u64)>,
}

#[cfg(all(test, target_os = "linux"))]
impl Drop for DisplacedCachedInode {
    fn drop(&mut self) {
        drop(self.cached.take());
        if let Some((governor, partition, weight)) = &self.charge {
            governor.release_for_partition(*partition, InodeCache::budget_category(), *weight);
        }
    }
}

fn approx_entry_size(cached: &CachedInode) -> u64 {
    let base: u64 = 128;
    let xattr_bytes: u64 = cached
        .inode
        .xattrs
        .iter()
        .map(|(k, v)| (k.len() + v.len()) as u64)
        .sum();
    let dir_bytes: u64 = cached
        .directory
        .as_ref()
        .map(|d| {
            d.iter()
                .map(|(k, v)| (k.len() + v.name.len() + 48) as u64)
                .sum()
        })
        .unwrap_or(0);
    base + xattr_bytes + dir_bytes
}

impl InodeCache {
    /// Cache authority classification per docs/cache-authority-model.md.
    /// This InodeCache is Authoritative for inode metadata caching.
    #[allow(dead_code)]
    pub(crate) const CACHE_AUTHORITY_CLASS: &str = "Authoritative";
    /// Return the cache authority classification at runtime.
    #[allow(dead_code)]
    pub fn cache_authority_class(&self) -> &'static str {
        Self::CACHE_AUTHORITY_CLASS
    }

    pub(crate) fn new(policy: InodeCachePolicy) -> Self {
        Self {
            policy,
            resident: Residents::default(),
            b1: Ghosts::new(),
            b2: Ghosts::new(),
            adaptive_p: 0,
            resident_bytes: 0,
            reuse_hints: ReuseHints::default(),
            tried_refusal_history: false,
            hits: 0,
            misses: 0,
            insertions: 0,
            evictions: 0,
            invalidations: 0,
            admission_bypasses: 0,
            t1_hits: 0,
            t2_hits: 0,
            b1_hits: 0,
            b2_hits: 0,
            evictions_from_t1: 0,
            evictions_from_t2: 0,
            admission_rejected_budget: 0,
            pressure_replacements: 0,
            admission_rejected_reserve: 0,
            admission_rejected_dirty_state: 0,
            poisoned_on_validate: 0,
            budget: None,
        }
    }

    /// Attach resource-governor accounting for per-inode cache state.
    pub(crate) fn set_governor(&mut self, governor: Governor, partition: BudgetPartitionKey) {
        self.clear();
        self.policy.max_bytes = self
            .policy
            .max_bytes
            .min(governor.partition_limit(partition, Self::budget_category()));
        self.budget = Some((governor, partition));
    }

    /// Update the mounted-dataset budget partition for future admissions.
    #[cfg(test)]
    pub(crate) fn set_budget_partition(&mut self, partition: BudgetPartitionKey) {
        self.clear();
        if let Some((_, old)) = &mut self.budget {
            *old = partition;
        }
    }

    fn budget_category() -> BudgetCategory {
        budget_category_for_cache_level(CacheBudgetLevel::InodeState)
    }

    fn admit_budget(&mut self, bytes: u64) -> bool {
        if let Some((governor, partition)) = &self.budget {
            if governor
                .admit_for_partition(*partition, Self::budget_category(), bytes)
                .is_err()
            {
                self.admission_rejected_budget = self.admission_rejected_budget.saturating_add(1);
                return false;
            }
        }
        true
    }

    fn release_budget(&self, bytes: u64) {
        if bytes != 0 {
            if let Some((governor, partition)) = &self.budget {
                governor.release_for_partition(*partition, Self::budget_category(), bytes);
            }
        }
    }

    fn prepare_refusal_history(&mut self) {
        if self.tried_refusal_history {
            return;
        }
        self.tried_refusal_history = true;
        let Some((governor, dataset)) = &self.budget else { return };
        if governor.partition_limit(*dataset, Self::budget_category()) == 0 {
            return;
        }
        let mut buckets = Vec::new();
        if buckets.try_reserve_exact(REFUSAL_BUCKETS).is_err() {
            return;
        }
        let bytes = (buckets.capacity() * size_of::<[Refusal; 4]>()) as u64;
        if governor.admit_for_partition(*dataset, Self::budget_category(), bytes).is_err() {
            return;
        }
        buckets.resize(REFUSAL_BUCKETS, [Refusal::default(); 4]);
        // No fixed evidence predates this first allocation attempt.
        self.reuse_hints = ReuseHints { inline: [Refusal::default(); 4], buckets };
    }

    fn entry_capacity(&self) -> usize {
        self.policy.max_entries
    }
    fn weight_capacity(&self) -> u64 {
        self.policy.max_bytes
    }
    fn total_ghosts(&self) -> usize {
        self.b1.len() + self.b2.len()
    }
    fn total_resident(&self) -> usize {
        self.resident.ends(ResidentLane::T1).len + self.resident.ends(ResidentLane::T2).len
    }

    fn resident_charge(&self) -> u64 {
        self.resident_bytes + self.resident.bytes()
    }

    fn total_resident_weight(&self) -> u64 {
        self.resident_bytes
    }

    fn total_ghost_weight(&self) -> u64 {
        self.b1.weight + self.b2.weight
    }

    fn release_empty_history(&mut self) {
        let released = self.b1.release_if_empty() + self.b2.release_if_empty();
        self.release_budget(released);
    }

    fn enforce_ghost_cap(&mut self) {
        let limit = 2 * self.weight_capacity();
        while self.total_resident_weight() + self.total_ghost_weight() > limit {
            if self.b1.len() >= self.b2.len() {
                self.b1.pop_oldest();
            } else {
                self.b2.pop_oldest();
            }
        }
    }

    fn enforce_ghost_entry_cap(&mut self) {
        let limit = 2 * self.entry_capacity();
        while self.total_ghosts() > limit {
            if self.b1.len() >= self.b2.len() {
                self.b1.pop_oldest();
            } else {
                self.b2.pop_oldest();
            }
        }
    }

    fn refill_victims(&mut self, incoming: u64, evict: bool) -> Option<(u64, usize)> {
        // Walk each lane oldest-first without moving any entries. The
        // preferred lane can change as the planned resident weight falls.
        let [t1, t2] = &self.resident.lanes;
        let mut next = [t1.oldest, t2.oldest];
        let mut remaining = [t1.len, t2.len];
        let mut unvisited = remaining;
        let before = self.resident_bytes;
        let mut recent = self.resident.recent_bytes;
        let mut weight = 0;
        let mut victims = 0;
        loop {
            let resident = before - weight;
            if remaining[0] + remaining[1] < self.entry_capacity()
                && resident <= self.weight_capacity() - incoming
            {
                return Some((weight, victims));
            }
            let first = usize::from(recent <= self.adaptive_p);
            let mut take = |lane: usize| {
                let lane_kind = [ResidentLane::T1, ResidentLane::T2][lane];
                while unvisited[lane] != 0 {
                    unvisited[lane] -= 1;
                    let slot = next[lane].expect("unvisited ARC slot is linked");
                    let entry = self.resident.entry(slot);
                    let recency = entry.recency;
                    let dirty = entry.dirty_state.is_dirty();
                    let guarded = matches!(
                        entry.reserve_guard,
                        ReserveGuardClass::Hard | ReserveGuardClass::Pinned
                    );
                    next[lane] = recency.newer;
                    if dirty {
                        if !evict {
                            self.admission_rejected_dirty_state =
                                self.admission_rejected_dirty_state.saturating_add(1);
                        } else {
                            self.resident.move_to_newest(slot, recency, lane_kind);
                        }
                    } else if guarded {
                        if !evict {
                            self.admission_rejected_reserve =
                                self.admission_rejected_reserve.saturating_add(1);
                        } else {
                            self.resident.move_to_newest(slot, recency, lane_kind);
                        }
                    } else {
                        remaining[lane] -= 1;
                        return Some(slot);
                    }
                }
                None
            };
            let slot = take(first).or_else(|| take(1 - first))?;
            let entry = self.resident.entry(slot);
            if entry.recency.lane == ResidentLane::T1 {
                recent -= entry.weight;
            }
            weight += entry.weight;
            victims += 1;
            if !evict {
                continue;
            }
            self.evict_slot(slot);
        }
    }

    fn evict_slot(&mut self, slot: Slot) {
        let entry = self.resident.entry(slot);
        let lane = entry.recency.lane;
        let ArcEntry { inode, weight: len, cached, .. } = self.resident.remove(slot);
        drop(cached);
        let ghosts = match lane {
            ResidentLane::T1 => {
                self.evictions_from_t1 = self.evictions_from_t1.saturating_add(1);
                &mut self.b1
            }
            ResidentLane::T2 => {
                self.evictions_from_t2 = self.evictions_from_t2.saturating_add(1);
                &mut self.b2
            }
        };
        // History may spend spare credit, never the incoming resident's
        // charge. A denied history fill does not undo a funded replacement.
        ghosts.remember(inode, len, |growth| {
            self.budget.as_ref().is_none_or(|(governor, dataset)| {
                governor
                    .admit_for_partition(*dataset, Self::budget_category(), growth)
                    .is_ok()
            })
        });
        self.resident_bytes = self.resident_bytes.saturating_sub(len);
        self.evictions = self.evictions.saturating_add(1);
        self.enforce_ghost_cap();
        self.enforce_ghost_entry_cap();
        self.release_empty_history();
    }

    // Tables and other caches can exhaust the dataset allowance before
    // the ARC reaches its own weight limit. On repeated demand, reuse one
    // funded slot. An unlucky scan must not walk the whole working set.
    fn pressure_victim(&self, incoming: u64) -> Option<Slot> {
        let [recent, frequent] = &self.resident.lanes;
        let lanes = if self.resident.recent_bytes <= self.adaptive_p {
            [frequent, recent]
        } else {
            [recent, frequent]
        };
        for lane in lanes {
            let mut next = lane.oldest;
            for _ in 0..4 {
                let Some(slot) = next else { break };
                let entry = self.resident.entry(slot);
                next = entry.recency.newer;
                if entry.weight >= incoming
                    && entry.weight <= incoming.saturating_mul(2)
                    && !entry.dirty_state.is_dirty()
                    && !matches!(entry.reserve_guard, ReserveGuardClass::Hard | ReserveGuardClass::Pinned)
                {
                    return Some(slot);
                }
            }
        }
        None
    }

    /// Read a resident record without promotion, ghost lookup or refill.
    #[cfg(target_os = "linux")]
    pub(crate) fn peek(&self, inode: InodeId) -> Option<&CachedInode> {
        let slot = self.resident.find(inode)?;
        Some(&self.resident.entry(slot).cached)
    }

    // ── Public API ──────────────────────────────────────────────────────
    /// Promote a cache hit and let the caller copy only the fields it needs.
    pub(crate) fn get(&mut self, inode_id: InodeId) -> Option<&CachedInode> {
        self.get_for(inode_id, InodeRefillProbe::General)
    }

    pub(crate) fn get_for(&mut self, inode_id: InodeId, probe: InodeRefillProbe) -> Option<&CachedInode> {
        if let Some(slot) = self.resident.find(inode_id) {
            let recency = self.resident.entry(slot).recency;
            match recency.lane {
                ResidentLane::T1 => self.t1_hits = self.t1_hits.saturating_add(1),
                ResidentLane::T2 => self.t2_hits = self.t2_hits.saturating_add(1),
            }
            self.hits = self.hits.saturating_add(1);
            self.resident
                .move_to_newest(slot, recency, ResidentLane::T2);
            return Some(&self.resident.entry(slot).cached);
        }

        self.misses = self.misses.saturating_add(1);
        if probe != InodeRefillProbe::General {
            self.prepare_refusal_history();
        }
        // Discovery cannot spend a ghost. Leave it for a data or stat request.
        if probe == InodeRefillProbe::Lookup {
            return None;
        }
        // Learn in bytes, not probes. A ghost remembers the record weight,
        // even when the next admission cannot retain the record.
        if let Some(weight) = self.b1.take_hit(inode_id) {
            self.reuse_hints.remember(inode_id, InodeRefillProbe::General);
            self.b1_hits = self.b1_hits.saturating_add(1);
            self.adaptive_p = self
                .adaptive_p
                .saturating_add(weight)
                .min(self.weight_capacity());
            self.enforce_ghost_cap();
        }
        if let Some(weight) = self.b2.take_hit(inode_id) {
            self.reuse_hints.remember(inode_id, InodeRefillProbe::General);
            self.b2_hits = self.b2_hits.saturating_add(1);
            self.adaptive_p = self.adaptive_p.saturating_sub(weight);
            self.enforce_ghost_cap();
        }

        self.release_empty_history();
        None
    }

    pub(crate) fn insert(&mut self, inode_id: InodeId, cached: CachedInode) {
        self.insert_for(inode_id, cached, InodeRefillProbe::General);
    }

    pub(crate) fn insert_for(&mut self, inode_id: InodeId, cached: CachedInode, probe: InodeRefillProbe) {
        let entry_size = approx_entry_size(&cached);

        if let Some(slot) = self.resident.find(inode_id) {
            let entry = self.resident.entry(slot);
            let old_size = entry.weight;
            let recency = entry.recency;
            if (self.resident_bytes - old_size).saturating_add(entry_size) > self.policy.max_bytes
                || (entry_size > old_size && !self.admit_budget(entry_size - old_size))
            {
                // A failed refresh must not serve the predecessor entry.
                self.remove(inode_id);
                return;
            }
            // Unlink at the previous weight before installing a resized record.
            self.resident.move_to_newest(slot, recency, ResidentLane::T2);
            let entry = self.resident.entry_mut(slot);
            entry.cached = cached;
            entry.weight = entry_size;
            entry.dirty_state = DirtyStateClass::Clean;
            entry.reserve_guard = ReserveGuardClass::Soft;
            self.resident_bytes = self
                .resident_bytes
                .saturating_sub(old_size)
                .saturating_add(entry_size);
            self.release_budget(old_size.saturating_sub(entry_size));
            return;
        }

        if entry_size > self.policy.max_bytes {
            self.admission_bypasses = self.admission_bypasses.saturating_add(1);
            return;
        }

        let Some((victim_bytes, victims)) = self.refill_victims(entry_size, false) else {
            self.admission_bypasses = self.admission_bypasses.saturating_add(1);
            return;
        };
        let Some(mut refill) =
            self.resident
                .prepare_refill(self.total_resident(), victims, self.entry_capacity())
        else {
            self.admission_bypasses = self.admission_bypasses.saturating_add(1);
            return;
        };
        // Account for capacity, not live slots. An unsuccessful fill leaves
        // the tables and the working set as they were before admission.
        let before = self.resident_charge();
        let mut after = self.resident_bytes - victim_bytes + entry_size + refill.bytes;
        let growth = after.saturating_sub(before);
        let mut lane = ResidentLane::T1;
        if growth != 0 && !self.admit_budget(growth) {
            if victims != 0 || !self.reuse_hints.remember(inode_id, probe) {
                return;
            }
            let Some(slot) = self.pressure_victim(entry_size) else {
                return;
            };
            let Some(reuse) = self.resident.prepare_refill(self.total_resident(), 1, self.entry_capacity()) else {
                return;
            };
            after = self.resident_bytes - self.resident.entry(slot).weight + entry_size + reuse.bytes;
            if after > before {
                return;
            }
            refill = reuse;
            self.evict_slot(slot);
            if matches!(probe, InodeRefillProbe::Stat | InodeRefillProbe::Xattr) {
                // The refusal or ghost already witnessed reuse. Keep this
                // refill out of the recent lane before another peer arrives.
                lane = ResidentLane::T2;
            }
            // Count only the committed exchange. A governor refusal or
            // a search without a suitable victim is not a replacement.
            self.pressure_replacements = self.pressure_replacements.saturating_add(1);
        } else if victims != 0 {
            let evicted = self.refill_victims(entry_size, true);
            assert_eq!(
                evicted,
                Some((victim_bytes, victims)),
                "funded ARC victims changed"
            );
        }
        // A discovery miss can preserve its ghost until a funded insert.
        if probe == InodeRefillProbe::Lookup {
            self.b1.forget(inode_id);
            self.b2.forget(inode_id);
        }
        if self.reuse_hints.buckets.is_empty() && probe == InodeRefillProbe::General {
            self.reuse_hints.inline = [Refusal::default(); 4];
        } else {
            self.reuse_hints.forget(inode_id);
        }
        let expected = refill.bytes;
        self.resident.install_refill(refill);
        self.resident_bytes += entry_size;
        self.resident.insert_new(inode_id, cached, entry_size, lane);
        debug_assert_eq!(self.resident.bytes(), expected);
        self.release_budget(before.saturating_sub(after));
        self.insertions = self.insertions.saturating_add(1);
        self.enforce_ghost_cap();
        self.enforce_ghost_entry_cap();
        self.release_empty_history();
    }

    pub(crate) fn remove(&mut self, inode_id: InodeId) {
        self.reuse_hints.forget(inode_id);
        if let Some(slot) = self.resident.find(inode_id) {
            let ArcEntry { weight, .. } = self.resident.remove(slot);
            self.resident_bytes = self.resident_bytes.saturating_sub(weight);
            let backing = self.release_empty_residents();
            self.release_budget(weight + backing);
            return;
        }
        self.b1.forget(inode_id);
        self.b2.forget(inode_id);
        self.release_empty_history();
    }

    pub(crate) fn invalidate(&mut self, inode_id: InodeId) {
        self.invalidations = self.invalidations.saturating_add(1);
        self.remove(inode_id);
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn invalidate_for_disposal(&mut self, inode_id: InodeId) -> Option<DisplacedCachedInode> {
        self.invalidations = self.invalidations.saturating_add(1);
        self.reuse_hints.forget(inode_id);
        let Some(slot) = self.resident.find(inode_id) else {
            self.b1.forget(inode_id);
            self.b2.forget(inode_id);
            self.release_empty_history();
            return None;
        };
        let ArcEntry { cached, weight, .. } = self.resident.remove(slot);
        self.resident_bytes = self.resident_bytes.saturating_sub(weight);
        let backing = self.release_empty_residents();
        self.release_budget(backing);
        let charge = self.budget.as_ref().map(|(governor, partition)| (governor.clone(), *partition, weight));
        Some(DisplacedCachedInode { cached: Some(cached), charge })
    }

    fn release_empty_residents(&mut self) -> u64 {
        if self.total_resident() != 0 {
            return 0;
        }
        let bytes = self.resident.bytes();
        self.resident = Residents::default();
        bytes
    }

    pub(crate) fn clear(&mut self) {
        let refusal_bytes = self.reuse_hints.bytes();
        self.reuse_hints = ReuseHints::default();
        self.tried_refusal_history = false;
        let backing = self.resident.bytes();
        self.resident = Residents::default();
        let history = self.b1.clear() + self.b2.clear();
        self.adaptive_p = 0;
        let bytes = std::mem::take(&mut self.resident_bytes);
        self.release_budget(bytes + backing + history + refusal_bytes);
    }

    #[allow(dead_code)] // INTENT: inode cache types for planned hot-inode lookup acceleration
    pub(crate) fn report(&self) -> InodeCacheReport {
        let r = self.total_resident();
        InodeCacheReport {
            spec: INODE_CACHE_SPEC,
            max_entries: self.policy.max_entries,
            max_bytes: self.policy.max_bytes,
            hits: self.hits,
            misses: self.misses,
            insertions: self.insertions,
            evictions: self.evictions,
            invalidations: self.invalidations,
            admission_bypasses: self.admission_bypasses,
            resident_entries: r,
            resident_bytes: self.resident_bytes,
            admission_rejected_budget: self.admission_rejected_budget,
            admission_rejected_reserve: self.admission_rejected_reserve,
            admission_rejected_dirty_state: self.admission_rejected_dirty_state,
            poisoned_on_validate: self.poisoned_on_validate,
        }
    }

    #[allow(dead_code)] // INTENT: inode cache types for planned hot-inode lookup acceleration
    pub(crate) fn lattice_report(&self) -> CacheLatticeReport {
        let r = self.total_resident();
        CacheLatticeReport {
            spec: INODE_CACHE_SPEC,
            total_entries: r,
            total_bytes: self.resident_charge() + self.b1.buffer_bytes() + self.b2.buffer_bytes()
                + self.reuse_hints.bytes(),
            entries_by_domain: {
                let mut a = [0usize; MemoryDomain::COUNT];
                a[MemoryDomain::AdapterServingHot as usize] = r;
                a
            },
            entries_by_class: {
                let mut a = [0usize; CacheClass::COUNT];
                a[CacheClass::PosixNamespaceMirror as usize] = r;
                a
            },
            poisoned_entries: 0,
            dirty_entries: 0,
            reserve_soft: r,
            reserve_hard: 0,
            reserve_pinned: 0,
        }
    }
}

impl Drop for InodeCache {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct InodeCachePolicy {
    pub max_entries: usize,
    pub max_bytes: u64,
}

impl Default for InodeCachePolicy {
    fn default() -> Self {
        Self {
            max_entries: crate::constants::DEFAULT_INODE_CACHE_MAX_ENTRIES,
            max_bytes: crate::constants::DEFAULT_INODE_CACHE_MAX_BYTES,
        }
    }
}

pub(crate) const INODE_CACHE_SPEC: &str = "inode cache: LocalFileSystem uses a bounded, non-authoritative, inode-id keyed ARC cache that accelerates inode record lookups without becoming publication, recovery, or allocator truth";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InodeCacheReport {
    pub spec: &'static str,
    pub max_entries: usize,
    pub max_bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub insertions: u64,
    pub evictions: u64,
    pub invalidations: u64,
    pub admission_bypasses: u64,
    pub resident_entries: usize,
    pub resident_bytes: u64,
    pub admission_rejected_budget: u64,
    pub admission_rejected_reserve: u64,
    pub admission_rejected_dirty_state: u64,
    pub poisoned_on_validate: u64,
}

impl InodeCacheReport {
    #[allow(dead_code)] // INTENT: inode cache types for planned hot-inode lookup acceleration
    pub(crate) fn is_bounded(&self) -> bool {
        self.resident_entries <= self.max_entries && self.resident_bytes <= self.max_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidefs_types_vfs_core::{Generation, NodeKind};

    fn cached(id: u64) -> CachedInode {
        CachedInode {
            inode: InodeRecord {
                rdev: 0,
                inode_id: InodeId::new(id),
                generation: Generation::new(1),
                facets: NodeKind::File.to_facets(),
                mode: 0o644,
                uid: 1000,
                gid: 1000,
                nlink: 1,
                size: 4096,
                data_version: 1,
                metadata_version: 1,
                posix_time: crate::types::PosixTimeRecord::now(),
                xattrs: BTreeMap::new(),
                dir_storage_kind: 0,
                xattr_storage_kind: 0,
                dir_rev: 0,
                subtree_rev: 0,
            },
            directory: None,
        }
    }

    fn policy() -> InodeCachePolicy {
        InodeCachePolicy {
            max_entries: 16,
            max_bytes: 1024 * 1024,
        }
    }

    fn inode_governor() -> Governor {
        Governor::new(tidefs_cache_core::GovernorConfig {
            total_budget_bytes: 128 << 10,
            data_cache_fraction: 0.0,
            meta_cache_fraction: 0.0,
            dirty_bytes_fraction: 0.0,
            inode_state_fraction: 1.0,
            cluster_queues_fraction: 0.0,
            misc_fraction: 0.0,
            auto_tune: false,
        })
        .unwrap()
    }

    fn partition_key(byte: u8) -> BudgetPartitionKey {
        BudgetPartitionKey::from_bytes([byte; 16])
    }

    #[test]
    fn ghost_weight_tracks_ordered_inserts_removals_and_clear() {
        let mut ghosts = Ghosts::new();
        let mut rows = Vec::new();
        for i in 0..512 {
            let id = InodeId::new(i % 23 + 1);
            let weight = i + 128;
            match i % 7 {
                0..=3 => {
                    ghosts.remember(id, weight, |_| true);
                    rows.insert(0, (id, weight));
                }
                4 => {
                    ghosts.pop_oldest();
                    rows.pop();
                }
                5 => {
                    let old = rows.iter().position(|(key, _)| *key == id);
                    assert_eq!(ghosts.take_hit(id), old.map(|i| rows[i].1));
                    if let Some(index) = old {
                        rows.remove(index);
                    }
                }
                _ => {
                    ghosts.forget(id);
                    rows.retain(|(key, _)| *key != id);
                }
            }
            assert!(ghosts.entries.iter().eq(&rows));
            assert_eq!(ghosts.weight, rows.iter().map(|(_, weight)| weight).sum::<u64>());
        }
        ghosts.clear();
        assert_eq!((ghosts.len(), ghosts.weight), (0, 0));
    }

    #[test]
    fn refused_index_growth_spends_no_credit_or_resident_slot() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let dataset = partition_key(1);
        let sibling = partition_key(2);
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), dataset);
        let limit = governor.partition_limit(dataset, category);
        for id in 1..=8 {
            cache.insert(InodeId::new(id), cached(id));
        }
        assert!(cache.get(InodeId::new(1)).is_some());
        assert_eq!(cache.resident.index.allocation_size(), 0);
        let before = cache.resident_charge();
        let cells = cache.resident.cells.capacity();
        let entry = approx_entry_size(&cached(9));
        let attributes = limit - before - entry;
        governor
            .admit_for_partition(dataset, category, attributes)
            .unwrap();
        governor
            .admit_for_partition(sibling, category, limit)
            .unwrap();

        cache.insert(InodeId::new(9), cached(9));
        assert_eq!(cache.admission_rejected_budget, 1);
        assert_eq!(cache.total_resident(), 8);
        assert_eq!(cache.resident.cells.capacity(), cells);
        assert_eq!(cache.resident.index.allocation_size(), 0);
        assert_eq!(cache.resident_charge(), before);
        assert_eq!(
            governor.partition_used(dataset, category),
            before + attributes
        );
        assert_eq!(governor.partition_used(sibling, category), limit);
        assert!(cache.resident.find(InodeId::new(9)).is_none());
        assert_eq!(cache.resident.ends(ResidentLane::T1).len, 7);
        assert_eq!(cache.resident.ends(ResidentLane::T2).len, 1);

        governor.release_for_partition(dataset, category, attributes);
        cache.insert(InodeId::new(9), cached(9));
        assert!(cache.resident.index.allocation_size() > 0);
        assert_eq!(
            governor.partition_used(dataset, category),
            cache.resident_charge()
        );
        assert_eq!(governor.partition_used(sibling, category), limit);
        assert_eq!(cache.lattice_report().total_bytes, cache.resident_charge());
        let backing = cache.resident.bytes();
        for id in 1..=8 {
            cache.invalidate(InodeId::new(id));
        }
        assert_eq!(governor.partition_used(dataset, category), backing + entry);
        cache.invalidate(InodeId::new(9));
        assert_eq!(cache.resident.bytes(), 0);
        assert_eq!(governor.partition_used(dataset, category), 0);
        assert_eq!(governor.category_used(category), limit);
    }

    #[test]
    fn mounted_ghost_buffers_stay_charged_until_freed() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let home = partition_key(1);
        let quiet = partition_key(2);
        let mut cache = InodeCache::new(InodeCachePolicy {
            max_entries: 2,
            ..policy()
        });
        cache.set_governor(governor.clone(), home);
        let bytes = approx_entry_size(&cached(1));
        governor
            .admit_for_partition(quiet, category, bytes)
            .unwrap();
        let check = |cache: &InodeCache| {
            let history = cache.b1.buffer_bytes() + cache.b2.buffer_bytes();
            assert_eq!(
                governor.partition_used(home, category),
                cache.resident_charge() + history
            );
            assert_eq!(governor.partition_used(quiet, category), bytes);
        };
        for id in 1..=4 {
            cache.insert(InodeId::new(id), cached(id));
        }
        assert_eq!(cache.b1.len(), 2);
        let charged = cache.b1.buffer_bytes();
        assert!(charged > 0);
        check(&cache);
        cache.invalidate(InodeId::new(1));
        assert_eq!(cache.b1.buffer_bytes(), charged);
        check(&cache);
        assert!(cache.get(InodeId::new(2)).is_none());
        assert_eq!(cache.b1.buffer_bytes(), 0);
        check(&cache);
        let priority = cache.adaptive_p;
        cache.insert(InodeId::new(5), cached(5));
        assert!(cache.b1.buffer_bytes() > 0);
        assert!(priority > 0);
        check(&cache);
        cache.clear();
        check(&cache);
        assert_eq!(governor.partition_used(home, category), 0);
    }

    #[test]
    fn refused_inodes_compete_only_after_their_own_repeat() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let home = partition_key(1);
        let cap = governor.partition_limit(home, category);
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), home);
        cache.insert(InodeId::new(1), cached(1));
        governor
            .admit_for_partition(home, category, cap - cache.resident_charge())
            .unwrap();
        for id in 2..=6 {
            cache.insert(InodeId::new(id), cached(id));
        }
        // Two fell off the end. Invalidation drops four but keeps five.
        cache.insert(InodeId::new(2), cached(2));
        cache.invalidate(InodeId::new(4));
        cache.insert(InodeId::new(4), cached(4));
        assert_eq!(cache.evictions, 0);
        assert_eq!(cache.pressure_replacements, 0);
        cache.insert(InodeId::new(5), cached(5));
        assert!(cache.resident.find(InodeId::new(5)).is_some());
        assert_eq!(cache.evictions, 1);
        // The successful admission ended the previous refusal sequence.
        cache.insert(InodeId::new(6), cached(6));
        assert_eq!(cache.evictions, 1);
        assert_eq!(governor.partition_used(home, category), cap);
        let mut sample = InodeArcActivity::default();
        sample.include(&cache);
        assert_eq!(sample.pressure_replacements, 1);
        assert!(sample.budget_refusals > sample.pressure_replacements);
        sample.pressure_replacements = u64::MAX;
        sample.include(&cache);
        assert_eq!(sample.pressure_replacements, u64::MAX);
    }

    #[test]
    fn fixed_history_is_charged_and_keeps_other_inodes_across_fills() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let home = partition_key(1);
        let cap = governor.partition_limit(home, category);
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), home);
        let stat = InodeRefillProbe::Stat;
        let a = InodeId::new(101);
        let b = InodeId::new(102);
        assert!(cache.get_for(a, stat).is_none());
        let bytes = cache.reuse_hints.bytes();
        assert_eq!(bytes, (REFUSAL_BUCKETS * size_of::<[Refusal; 4]>()) as u64);
        assert_eq!(governor.partition_used(home, category), bytes);
        cache.insert(InodeId::new(1), cached(1));
        governor.admit_for_partition(home, category, cap - bytes - cache.resident_charge()).unwrap();
        for id in 101..=132 {
            cache.insert_for(InodeId::new(id), cached(id), stat);
        }
        assert_eq!(cache.pressure_replacements, 0);
        cache.insert_for(a, cached(a.get()), stat);
        cache.insert_for(b, cached(b.get()), stat);
        assert_eq!(cache.pressure_replacements, 2);
        assert_eq!(order(&cache.resident, ResidentLane::T2), [b.get()]);
        assert_eq!(governor.partition_used(home, category), cap);
        cache.clear();
        assert_eq!(cache.reuse_hints.bytes(), 0);
        assert!(governor.partition_used(home, category) < cap - bytes);
    }

    #[test]
    fn fixed_inode_refill_needs_its_own_repeat() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let home = partition_key(1);
        let cap = governor.partition_limit(home, category);
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), home);
        let hot = InodeId::new(1);
        let cold = InodeId::new(2);
        cache.insert(hot, cached(1));
        assert!(cache.get(hot).is_some());
        governor.admit_for_partition(home, category, cap - cache.resident_charge()).unwrap();
        for probe in [InodeRefillProbe::Lookup, InodeRefillProbe::Stat, InodeRefillProbe::Xattr] {
            assert!(cache.get_for(cold, probe).is_none());
            cache.insert_for(cold, cached(2), probe);
            assert!(cache.resident.find(hot).is_some());
            assert!(cache.resident.find(cold).is_none());
        }
        assert_eq!(cache.pressure_replacements, 0);
        cache.insert_for(cold, cached(2), InodeRefillProbe::Xattr);
        assert_eq!(order(&cache.resident, ResidentLane::T2), [cold.get()]);
        assert_eq!(cache.pressure_replacements, 1);
        assert_eq!(governor.partition_used(home, category), cap);
    }

    #[test]
    fn confirmed_refills_spend_older_slots_before_each_other() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let home = partition_key(1);
        let cap = governor.partition_limit(home, category);
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), home);
        for id in 1..=4 {
            let inode = InodeId::new(id);
            cache.insert(inode, cached(id));
            assert!(cache.get(inode).is_some());
        }
        governor.admit_for_partition(home, category, cap - cache.resident_charge()).unwrap();
        for id in 11..=14 {
            let inode = InodeId::new(id);
            cache.insert_for(inode, cached(id), InodeRefillProbe::Stat);
            cache.insert_for(inode, cached(id), InodeRefillProbe::Stat);
        }
        assert_eq!(order(&cache.resident, ResidentLane::T2), [14, 13, 12, 11]);
        assert_eq!(cache.pressure_replacements, 4);
        assert_eq!(governor.partition_used(home, category), cap);
    }

    #[test]
    fn ghost_reuse_is_enough_for_one_prepaid_exchange() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let home = partition_key(1);
        let cap = governor.partition_limit(home, category);
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), home);
        let old = InodeId::new(1);
        let next = InodeId::new(2);
        cache.insert(old, cached(1));
        // Leave room for one history buffer but not another record.
        let spare = 4 * size_of::<(InodeId, u64)>() as u64;
        governor
            .admit_for_partition(home, category, cap - cache.resident_charge() - spare)
            .unwrap();
        cache.insert(next, cached(2));
        assert!(cache.resident.find(old).is_some());
        cache.insert(next, cached(2));
        assert!(cache.resident.find(next).is_some());
        assert!(cache.get(old).is_none());
        assert_eq!(cache.b1_hits, 1);
        cache.insert(old, cached(1));
        assert!(cache.resident.find(old).is_some());
        assert!(cache.resident.find(next).is_none());
        assert!(governor.partition_used(home, category) <= cap);
        assert!(cache.get(next).is_none());
        cache.invalidate(next);
        cache.insert(next, cached(2));
        assert!(cache.resident.find(old).is_some());
    }

    #[test]
    fn mounted_ghost_refusal_keeps_the_funded_replacement() {
        let governor = inode_governor();
        let category = BudgetCategory::InodeState;
        let home = partition_key(1);
        let mut cache = InodeCache::new(InodeCachePolicy {
            max_entries: 1,
            ..policy()
        });
        cache.set_governor(governor.clone(), home);
        cache.insert(InodeId::new(1), cached(1));
        let resident = cache.resident_charge();
        let cap = governor.partition_limit(home, category);
        governor
            .admit_for_partition(home, category, cap - resident)
            .unwrap();
        cache.insert(InodeId::new(2), cached(2));
        assert!(cache.get(InodeId::new(2)).is_some());
        assert_eq!(cache.b1.buffer_bytes(), 0);
        assert_eq!(governor.partition_used(home, category), cap);
        drop(cache);
        assert_eq!(governor.partition_used(home, category), cap - resident);
    }

    #[test]
    fn governor_charges_inode_entries_to_inode_state() {
        let governor = inode_governor();
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), partition_key(1));
        let id = InodeId::new(1);
        let entry = cached(1);
        let entry_size = approx_entry_size(&entry);

        cache.insert(id, entry);
        let entry_size = entry_size + cache.resident.bytes();
        assert_eq!(
            governor.category_used(BudgetCategory::InodeState),
            entry_size
        );
        assert_eq!(governor.category_used(BudgetCategory::DataCache), 0);

        cache.invalidate(id);
        assert_eq!(governor.category_used(BudgetCategory::InodeState), 0);
    }

    #[test]
    fn governor_charges_inode_entries_to_dataset_partition() {
        let governor = inode_governor();
        let partition = partition_key(0x22);
        let mut cache = InodeCache::new(policy());
        cache.set_governor(governor.clone(), partition);
        let id = InodeId::new(1);
        let entry = cached(1);
        let entry_size = approx_entry_size(&entry);

        cache.insert(id, entry);
        let entry_size = entry_size + cache.resident.bytes();
        assert_eq!(
            governor.partition_used(partition, BudgetCategory::InodeState),
            entry_size
        );
        assert_eq!(
            governor.category_used(BudgetCategory::InodeState),
            entry_size
        );

        cache.invalidate(id);
        assert_eq!(
            governor.partition_used(partition, BudgetCategory::InodeState),
            0
        );
        assert_eq!(governor.category_used(BudgetCategory::InodeState), 0);
    }

    #[test]
    fn dropping_inode_cache_releases_only_its_partition() {
        let governor = inode_governor();
        let mut a = InodeCache::new(policy());
        let mut b = InodeCache::new(policy());
        a.set_governor(governor.clone(), partition_key(1));
        b.set_governor(governor.clone(), partition_key(2));
        let entry = cached(1);
        let weight = approx_entry_size(&entry);
        a.insert(InodeId::new(1), entry);
        b.insert(InodeId::new(1), cached(1));
        let weight = weight + b.resident.bytes();
        drop(a);
        assert_eq!(
            governor.partition_used(partition_key(1), BudgetCategory::InodeState),
            0
        );
        assert_eq!(
            governor.partition_used(partition_key(2), BudgetCategory::InodeState),
            weight
        );
        assert_eq!(governor.category_used(BudgetCategory::InodeState), weight);
    }

    #[test]
    fn refused_refill_keeps_both_resident_lanes_and_their_charge() {
        let governor = inode_governor();
        let dataset = partition_key(1);
        let sibling = partition_key(2);
        let category = BudgetCategory::InodeState;
        let cap = governor.partition_limit(dataset, category);
        let mut cache = InodeCache::new(InodeCachePolicy {
            max_entries: 2,
            max_bytes: cap,
        });
        cache.set_governor(governor.clone(), dataset);
        let (first, hot, fresh) = (InodeId::new(1), InodeId::new(2), InodeId::new(3));
        cache.insert(first, cached(1));
        cache.insert(hot, cached(2));
        assert!(cache.get(hot).is_some());

        let resident = cache.resident_charge();
        let shared_attr_weight = cap - resident;
        governor
            .admit_for_partition(dataset, category, shared_attr_weight)
            .unwrap();
        governor
            .admit_for_partition(sibling, category, cap)
            .unwrap();
        let incoming = || {
            let mut inode = cached(3);
            inode
                .inode
                .xattrs
                .insert(b"user.fill".to_vec(), vec![5; 64]);
            inode
        };
        cache.insert(fresh, incoming());
        assert_eq!(cache.admission_rejected_budget, 1);
        assert_eq!(cache.total_resident(), 2);
        for (lane, id) in [(ResidentLane::T1, first), (ResidentLane::T2, hot)] {
            let oldest = cache.resident.ends(lane).oldest.unwrap();
            assert_eq!(cache.resident.entry(oldest).inode, id);
        }
        assert!(cache.resident.find(fresh).is_none());
        assert_eq!(cache.total_ghosts(), 0);
        assert_eq!(governor.partition_used(dataset, category), cap);

        governor.release_for_partition(dataset, category, shared_attr_weight);
        let growth = approx_entry_size(&incoming()) - approx_entry_size(&cached(1));
        cache.insert(fresh, incoming());
        assert!(cache.resident.find(first).is_none());
        assert!(cache.resident.find(hot).is_some());
        assert!(cache.resident.find(fresh).is_some());
        assert_eq!(cache.total_ghosts(), 1);
        assert_eq!(
            governor.partition_used(dataset, category),
            resident + growth + cache.b1.buffer_bytes()
        );
        assert_eq!(governor.partition_used(sibling, category), cap);
    }

    #[test]
    fn basic_hit_miss() {
        let mut cache = InodeCache::new(policy());
        let id = InodeId::new(1);
        assert!(cache.get(id).is_none());
        cache.insert(id, cached(1));
        assert!(cache.get(id).is_some());
    }

    #[test]
    fn inode_cache_hits_borrow_the_resident_directory() {
        let id = InodeId::new(1);
        let mut inode = cached(1);
        inode.inode.facets = NodeKind::Dir.to_facets();
        inode.inode.mode = 0o40755;
        let name = b"child".to_vec();
        let directory = inode.directory.insert(DirectoryTable::from([(
            name.clone(),
            NamespaceEntry {
                name,
                inode_id: InodeId::new(2),
                generation: Generation::new(1),
                facets: NodeKind::File.to_facets(),
                mode: 0o644,
            },
        )]));
        let child = std::ptr::from_ref(directory.values().next().unwrap());
        let mut cache = InodeCache::new(policy());
        cache.insert(id, inode);

        for _ in 0..2 {
            let hit = cache.get(id).unwrap();
            let entry = hit.directory.as_ref().unwrap().values().next().unwrap();
            assert!(std::ptr::eq(entry, child));
        }
    }

    #[test]
    fn promotes_to_t2() {
        let mut cache = InodeCache::new(policy());
        let id = InodeId::new(1);
        cache.insert(id, cached(1));
        assert_eq!(cache.resident.ends(ResidentLane::T1).len, 1);
        cache.get(id);
        assert_eq!(cache.resident.ends(ResidentLane::T1).len, 0);
        assert_eq!(cache.resident.ends(ResidentLane::T2).len, 1);
    }

    #[test]
    fn respects_max_entries() {
        let mut cache = InodeCache::new(InodeCachePolicy {
            max_entries: 3,
            max_bytes: 1024 * 1024,
        });
        for i in 0..5 {
            cache.insert(InodeId::new(i), cached(i));
        }
        assert!(cache.total_resident() <= 3);
    }

    #[test]
    fn remove_clears() {
        let mut cache = InodeCache::new(policy());
        let id = InodeId::new(1);
        cache.insert(id, cached(1));
        cache.get(id);
        cache.remove(id);
        assert!(cache.get(id).is_none());
    }

    #[test]
    fn invalidate_counter() {
        let mut cache = InodeCache::new(policy());
        cache.insert(InodeId::new(1), cached(1));
        cache.invalidate(InodeId::new(1));
        assert_eq!(cache.report().invalidations, 1);
    }

    #[test]
    fn arc_ghost_hit_adapts_p_by_weight() {
        let mut cache = InodeCache::new(InodeCachePolicy {
            max_entries: 2,
            max_bytes: 1024 * 1024,
        });
        let k1 = InodeId::new(1);
        let k2 = InodeId::new(2);
        let k3 = InodeId::new(3);

        cache.insert(k1, cached(1));
        cache.insert(k2, cached(2));
        assert_eq!(cache.resident.ends(ResidentLane::T1).len, 2);

        // Evict k1 by inserting k3.
        cache.insert(k3, cached(3));
        assert!(
            cache.b1.entries.iter().any(|(k, _w)| *k == k1),
            "k1 should be in B1"
        );

        // Ghost hit on k1 should increase p.
        let p_before = cache.adaptive_p;
        cache.get(k1); // B1 ghost hit
        assert_eq!(cache.adaptive_p - p_before, approx_entry_size(&cached(1)));
        cache.get(k2); // One recent and one frequent record at the target.
        cache.insert(k1, cached(1));
        assert!(cache.resident.find(k3).is_some());
        assert!(cache.resident.find(k2).is_none());
        assert!(cache.get(k2).is_none()); // B2 gives the bytes back to T2.
        assert_eq!(cache.adaptive_p, p_before);
    }

    fn order(resident: &Residents, lane: ResidentLane) -> Vec<u64> {
        let ends = resident.ends(lane);
        let mut cursor = ends.newest;
        let mut previous = None;
        let mut keys = Vec::new();
        // Exactly len occupied cells must lead to the tail with no cycle.
        for _ in 0..ends.len {
            let slot = cursor.expect("missing resident link");
            let entry = resident.entry(slot);
            assert_eq!(resident.find(entry.inode), Some(slot));
            assert_eq!(entry.recency.lane, lane);
            assert_eq!(entry.recency.newer, previous);
            keys.push(entry.inode.get());
            previous = cursor;
            cursor = entry.recency.older;
        }
        assert_eq!(cursor, None);
        assert_eq!(previous, ends.oldest);
        keys
    }

    #[test]
    fn indexed_recency_matches_ordered_lanes_across_slot_reuse() {
        let mut cache = InodeCache::new(InodeCachePolicy {
            max_entries: 48,
            max_bytes: 1024 * 1024,
        });
        let mut recent = Vec::new();
        let mut frequent = Vec::new();
        let mut rng = 601_256_u64;
        for step in 0..2048 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let key = (rng >> 32) % 80 + 1;
            let id = InodeId::new(key);
            let t1 = recent.iter().position(|k| *k == key);
            let t2 = frequent.iter().position(|k| *k == key);
            match (rng >> 56) % 4 {
                0 => {
                    if let Some(i) = t1 {
                        recent.remove(i);
                    } else if let Some(i) = t2 {
                        frequent.remove(i);
                    }
                    cache.invalidate(id);
                    assert!(cache.resident.find(id).is_none());
                }
                1 => {
                    let ptr = cache
                        .resident
                        .find(id)
                        .map(|slot| std::ptr::from_ref(&cache.resident.entry(slot).cached));
                    let hit = cache.get(id);
                    if t1.is_some() || t2.is_some() {
                        assert_eq!(hit.map(std::ptr::from_ref), ptr, "hit moved the inode");
                        assert_eq!(hit.unwrap().inode.inode_id, id);
                        if let Some(i) = t1 {
                            recent.remove(i);
                        }
                        if let Some(i) = t2 {
                            frequent.remove(i);
                        }
                        frequent.insert(0, key);
                    } else {
                        assert!(hit.is_none());
                    }
                }
                _ => {
                    if let Some(i) = t1 {
                        recent.remove(i);
                        frequent.insert(0, key);
                    } else if let Some(i) = t2 {
                        frequent.remove(i);
                        frequent.insert(0, key);
                    } else {
                        if recent.len() + frequent.len() == 48 {
                            if recent.len() as u64 * 128 > cache.adaptive_p || frequent.is_empty() {
                                recent.pop().unwrap();
                            } else {
                                frequent.pop().unwrap();
                            }
                        }
                        recent.insert(0, key);
                    }
                    cache.insert(id, cached(key));
                }
            }
            assert_eq!(
                order(&cache.resident, ResidentLane::T1),
                recent,
                "step {step}"
            );
            assert_eq!(
                order(&cache.resident, ResidentLane::T2),
                frequent,
                "step {step}"
            );
            assert_eq!(
                cache.resident_bytes,
                128 * (recent.len() + frequent.len()) as u64
            );
            assert_eq!(cache.resident.recent_bytes, 128 * recent.len() as u64);
            assert!(cache.resident.cells.len() <= 48);
        }
        assert_eq!(cache.resident.cells.len(), 48);
        assert_ne!(cache.resident.index.allocation_size(), 0);
        cache.clear();
        let id = InodeId::new(199);
        cache.insert(id, cached(199));
        assert_eq!(order(&cache.resident, ResidentLane::T1), [199]);
        assert_eq!(cache.get(id).unwrap().inode.inode_id, id);
        assert_eq!(order(&cache.resident, ResidentLane::T2), [199]);
    }

    #[test]
    fn weight_capacity_evicts_by_bytes() {
        let mut cache = InodeCache::new(InodeCachePolicy {
            max_entries: 100,
            max_bytes: 200,
        });
        cache.insert(InodeId::new(1), cached(1));
        cache.insert(InodeId::new(2), cached(2));
        cache.insert(InodeId::new(3), cached(3));
        let report = cache.report();
        assert!(report.resident_bytes <= 200, "must respect byte budget");
        assert!(report.is_bounded());
    }
}
