// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! ## Authority Classification (per docs/cache-authority-model.md)
//!
//! This is a **Derived** daemon-local read cache over authoritative
//! filesystem content. It remains a separate dispatch path from
//! `tidefs-cache-core::PageCache`; removing the local filesystem's former
//! whole-file cache does not implicitly route adapter reads through cache-core.
//! It must not grow dirty-data ownership or page-level authority.
//!
use hashbrown::HashMap;
use std::borrow::Borrow;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, Weak};
use std::{collections::{hash_map::RandomState, VecDeque}, fmt};
use tidefs_cache_core::{BudgetCategory, BudgetPartitionKey, Governor};

#[cfg(target_os = "linux")]
mod hosted;
#[cfg(target_os = "linux")]
pub(crate) use hosted::HostedRead;

/// Default byte limit for the FUSE read cache (64 MiB).
///
/// The byte limit bounds total cached data independently of the entry-count
/// limit.  A 256-entry cache of 100 MB files could otherwise retain about
/// 25 GB and risk OOM.
pub const DEFAULT_READ_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

// A unit of cache addressing, independent of the kernel's page size.
const WINDOW_UNIT: u64 = 4096;

const DISPLACED_PAGES: usize = 8;
const BITMAP_BYTES: usize = size_of::<u64>();
const WIDE_BITMAP_BYTES: usize = size_of::<u128>();
const PAGE_BYTES: usize = WINDOW_UNIT as usize;
static WHOLE_FILE_ZEROS: [u8; 128 * 1024] = [0; 128 * 1024];

const MAX_CLUSTER_PAYLOAD: usize = 1 << 20;
// Limit work under the cache and engine locks. Larger disjoint writes
// still preserve the entry without touching its payload.
pub(super) const MAX_OVERWRITE_REFRESH: usize = 16 * 1024;

// Bitmap positions cover whole, naturally aligned requests. Keep all
// absolute addresses and displacement history in 4 KiB file pages.
fn packed_stride(len: usize) -> Option<u32> {
    (len.is_power_of_two() && (PAGE_BYTES..=128 * 1024).contains(&len))
        .then_some((len / PAGE_BYTES) as u32)
}

// Move the span just far enough to include page. Shifts never wrap bits
// around to the other end, even for jumps of 128 or more pages.
fn shift_span(base: u32, mask: u128, page: u32) -> (u32, u128) {
    let next = base.clamp(page.saturating_sub(u128::BITS - 1), page);
    let bits = if next < base {
        mask.checked_shl(base - next).unwrap_or(0)
    } else {
        mask.checked_shr(next - base).unwrap_or(0)
    };
    (next, bits)
}

// Keep only demand evidence. Body page zero means no body miss yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeaderMiss {
    None,
    Page,
    SameWidth,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WindowMiss {
    ino: u64,
    body: u32,
    previous_body: u32,
    // Relative to previous_body. Zero means no older compatible miss.
    older_delta: i16,
    // Bit i records a miss at window index seen_base + i.
    seen_base: u32,
    seen: [u8; WIDE_BITMAP_BYTES],
    // Newest first. Only the occupied prefix can include the header.
    displaced: [u32; DISPLACED_PAGES],
    displaced_len: u8,
    cycle: bool,
    header: HeaderMiss,
    size: NonZeroU32,
    generation: u64,
}

impl WindowMiss {
    fn cold_repeat(&mut self, page: u32) -> bool {
        let Some(stride) = packed_stride(self.size.get() as usize) else { return false };
        if !page.is_multiple_of(stride) || self.displaced_len != 0 {
            return false;
        }
        let page = page / stride;
        let (base, mask) = shift_span(self.seen_base, u128::from_le_bytes(self.seen), page);
        let bit = 1_u128 << (page - base);
        self.seen_base = base;
        self.seen = (mask | bit).to_le_bytes();
        mask & bit != 0
    }

    fn displaced_index(&self, page: u32) -> Option<usize> {
        self.displaced[..usize::from(self.displaced_len)].iter().position(|&p| p == page)
    }

    fn remember_displacement(&mut self, incoming: u32, outgoing: u32) {
        self.seen.fill(0);
        // Drop the returning page, or the oldest if the list is full.
        let end = self.displaced_index(incoming).unwrap_or_else(|| {
            self.displaced_len = (self.displaced_len + 1).min(DISPLACED_PAGES as u8);
            usize::from(self.displaced_len - 1)
        });
        self.displaced.copy_within(..end, 1);
        self.displaced[0] = outgoing;
    }
}

// Keep exact starts when a file leaves the four detailed histories.
// A summary carries neither scan bits nor evidence of payload displacement.
#[derive(Clone, Copy, Debug)]
struct WindowSummary {
    generation: u64,
    // First inode of the aligned group, or the sole inode for One.
    first: u64,
    size: NonZeroU32,
    files: SummaryFiles,
}

// Both a miss summary and a refusal group have eleven bytes for page
// starts. Zero means absent, so headers always keep the bitmap layout.
const OFFSET_CELLS: usize = 11;

// Convert only a singleton. Never split a shared 32-inode bitmap.
fn offset_pair(first: u64, bits: u32, saved: u32, ino: u64, page: u32) -> Option<(u64, [u8; OFFSET_CELLS])> {
    if !bits.is_power_of_two() || !(1..=255).contains(&saved) || !(1..=255).contains(&page) {
        return None;
    }
    let index = ino % OFFSET_CELLS as u64;
    let base = ino - index;
    let old = (first + u64::from(bits.trailing_zeros())).checked_sub(base)?;
    let mut pages = [0; OFFSET_CELLS];
    *pages.get_mut(usize::try_from(old).ok()?)? = saved as u8;
    pages[index as usize] = page as u8;
    Some((base, pages))
}

#[derive(Clone, Copy, Debug)]
enum SummaryFiles {
    Nearby { body: u32, members: u32, header: HeaderMiss },
    Offsets([u8; OFFSET_CELLS]),
    One { body: u32, previous_body: u32, older_delta: i16, header: HeaderMiss },
}

impl WindowSummary {
    fn save(miss: WindowMiss) -> Self {
        let WindowMiss { ino, generation, size, body, previous_body, older_delta, header, .. } = miss;
        let (first, files) = if previous_body == 0 {
            let index = ino % 32;
            (ino - index, SummaryFiles::Nearby { body, members: 1 << index, header })
        } else {
            (ino, SummaryFiles::One { body, previous_body, older_delta, header })
        };
        Self { generation, first, size, files }
    }

    fn include(&mut self, miss: &WindowMiss, pack: bool) -> bool {
        if self.generation != miss.generation || self.size != miss.size {
            return false;
        }
        if let SummaryFiles::Nearby { body, members, header } = &mut self.files {
            let index = miss.ino % 32;
            if self.first == miss.ino - index && *header == miss.header && *body == miss.body {
                *members |= 1 << index;
                return true;
            }
        }
        if miss.header != HeaderMiss::None {
            return false;
        }
        match &mut self.files {
            SummaryFiles::Offsets(pages) => {
                let index = miss.ino % OFFSET_CELLS as u64;
                if self.first != miss.ino - index || !(1..=255).contains(&miss.body) {
                    return false;
                }
                pages[index as usize] = miss.body as u8;
            }
            SummaryFiles::Nearby { body, members, header: HeaderMiss::None } if pack => {
                let Some((first, pages)) = offset_pair(self.first, *members, *body, miss.ino, miss.body) else {
                    return false;
                };
                self.first = first;
                self.files = SummaryFiles::Offsets(pages);
            }
            _ => return false,
        }
        true
    }

    fn take(slot: &mut Option<Self>, ino: u64) -> Option<WindowMiss> {
        let summary = slot.as_mut()?;
        let index = ino.checked_sub(summary.first)?;
        let (body, header, previous_body, older_delta, empty) = match &mut summary.files {
            SummaryFiles::Nearby { body, members, header } => {
                if index >= 32 || *members & (1 << index) == 0 {
                    return None;
                }
                *members &= !(1 << index);
                (*body, *header, 0, 0, *members == 0)
            }
            SummaryFiles::Offsets(pages) => {
                let cell = pages.get_mut(usize::try_from(index).ok()?)?;
                let body = std::mem::take(cell);
                if body == 0 {
                    return None;
                }
                (u32::from(body), HeaderMiss::None, 0, 0, *pages == [0; OFFSET_CELLS])
            }
            SummaryFiles::One { body, previous_body, older_delta, header } => {
                if index != 0 {
                    return None;
                }
                (*body, *header, *previous_body, *older_delta, true)
            }
        };
        let miss = WindowMiss {
            ino, generation: summary.generation, size: summary.size, body,
            previous_body, older_delta, header,
            cycle: false, seen_base: 0, seen: [0; WIDE_BITMAP_BYTES],
            displaced: [0; DISPLACED_PAGES], displaced_len: 0,
        };
        if empty {
            *slot = None;
        }
        Some(miss)
    }
}

const WINDOW_SUMMARIES: usize = 8;
const WINDOW_HINTS: usize = 4;
const MAX_CHANCES: u8 = 2;

const FIRST_READ_SLOTS: usize = 256;
const MAX_MOUNT_SLOTS: usize = 1024;
// A walk to the ceiling displaces 768 files. At most two groups of
// 64 consecutive inode numbers in that span map to the same pair.
const FILE_RETURN_PAIRS: usize = MAX_MOUNT_SLOTS / 64 / 2;

// Keep only cold victim identities, never data. Exact tags make a
// collision forget demand rather than grant a slot to another inode.
#[derive(Debug, Default)]
struct FileReturns {
    pairs: [[(u64, u64); 2]; FILE_RETURN_PAIRS],
    // Shorter runs also occur while switching between sets that fit.
    displaced: usize,
}

impl FileReturns {
    // Report the number of identities a different group displaced.
    fn remember(&mut self, ino: u64) -> u64 {
        let group = ino / 64;
        let [recent, older] = &mut self.pairs[group as usize % FILE_RETURN_PAIRS];
        // Keep the most recently recorded group first. Reuse an empty
        // front slot unless the other slot already holds this group.
        if recent.0 != group && (older.0 == group || recent.1 != 0) {
            std::mem::swap(recent, older);
        }
        let mut lost = 0;
        if recent.0 != group {
            lost = u64::from(recent.1.count_ones());
            *recent = (group, 0);
        }
        recent.1 |= 1 << (ino % 64);
        self.displaced = (self.displaced + 1).min(FIRST_READ_SLOTS);
        lost
    }

    fn take(&mut self, ino: u64) -> bool {
        let group = ino / 64;
        let [recent, older] = &mut self.pairs[group as usize % FILE_RETURN_PAIRS];
        let (tag, bits) = if recent.0 == group { recent } else { older };
        let bit = 1 << (ino % 64);
        if *tag != group || *bits & bit == 0 {
            return false;
        }
        *bits &= !bit;
        true
    }
}

// A bypass is not a governor refusal. Keep its evidence separate so it
// cannot qualify an incoming file to take a sibling mount's credit.
const SCAN_GROUPS: usize = 8;

#[derive(Debug, Default, PartialEq, Eq)]
enum ScanMode {
    #[default]
    Idle,
    Mixed(usize),
    MixedBytes { remaining: usize, width: usize },
    SmallerTail { bytes_left: usize, width: usize, tail_max: usize },
    Full,
}

#[derive(Debug, Default)]
struct ScanGroup {
    group: u64,
    generation: u64,
    len: usize,
    seen: u64,
}

#[derive(Debug, Default)]
struct HotScan {
    mode: ScanMode,
    last: Option<(u64, u64, usize)>, // immediate repeat in mixed mode
    groups: [ScanGroup; SCAN_GROUPS],
    used: usize,
    next: usize,
    skipped: usize,
}

impl HotScan {
    fn reset(&mut self) {
        self.mode = ScanMode::Idle;
        self.last = None;
        self.end_epoch();
    }

    fn end_epoch(&mut self) {
        self.used = 0;
        self.next = 0;
        self.skipped = 0;
    }

    fn bypass(&mut self, ino: u64, generation: u64, len: usize) -> bool {
        match &mut self.mode {
            ScanMode::Idle => false,
            ScanMode::Mixed(remaining) | ScanMode::MixedBytes { remaining, .. } => {
                let key = (ino, generation, len);
                if *remaining == 0 || self.last == Some(key) {
                    return false;
                }
                *remaining -= 1;
                self.last = Some(key);
                true
            }
            ScanMode::SmallerTail { bytes_left, width, tail_max } => {
                if len <= *tail_max || len > *width || len > *bytes_left {
                    return false;
                }
                let left = *bytes_left - len;
                let (width, tail_max) = (*width, *tail_max);
                if !self.bypass_full(ino, generation, len) {
                    return false;
                }
                self.mode = ScanMode::SmallerTail { bytes_left: left, width, tail_max };
                true
            }
            ScanMode::Full => self.bypass_full(ino, generation, len),
        }
    }

    fn group_index(&self, group: u64, generation: u64, len: usize) -> Option<usize> {
        self.groups[..self.used].iter().position(|g| {
            (g.group, g.generation, g.len) == (group, generation, len)
        })
    }

    fn exhausted_smaller_tail_return(&self, ino: u64, generation: u64, len: usize) -> bool {
        matches!(self.mode, ScanMode::SmallerTail { bytes_left, width, .. }
            if width == len && bytes_left < len)
            && self.group_index(ino / 64, generation, len)
                .is_some_and(|index| self.groups[index].seen & (1 << (ino % 64)) != 0)
    }

    fn bypass_full(&mut self, ino: u64, generation: u64, len: usize) -> bool {
        let group = ino / 64;
        let bit = 1 << (ino % 64);
        let matching = self.group_index(group, generation, len);
        if matching.is_some_and(|index| self.groups[index].seen & bit != 0) {
            return false;
        }
        // Keep the first group through up to MAX_MOUNT_SLOTS bypasses.
        // Even a sparse repeating set can reuse that anchor after the
        // other groups have turned over. Start a fresh epoch on churn.
        if self.skipped == MAX_MOUNT_SLOTS {
            self.end_epoch();
        } else if let Some(index) = matching {
            self.groups[index].seen |= bit;
            self.skipped += 1;
            return true;
        }
        let index = if self.used < SCAN_GROUPS {
            self.used += 1;
            self.used - 1
        } else {
            let index = self.next;
            self.next = (index + 1) % (SCAN_GROUPS - 1);
            1 + index
        };
        self.groups[index] = ScanGroup { group, generation, len, seen: bit };
        self.skipped += 1;
        true
    }

    fn forget(&mut self, ino: u64) {
        if self.last.is_some_and(|last| last.0 == ino) {
            self.last = None;
        }
        for g in &mut self.groups[..self.used] {
            if g.group == ino / 64 {
                g.seen &= !(1 << (ino % 64));
            }
        }
    }
}

const FILL_TICKET_CAPACITY: usize = 16;
// Exact invalidation drops the bytes and hints for the changed inode.
const LIVE_HISTORY_TAG: u64 = 0;
// Small misses share the fixed worker lane when recent owner demand
// suggests another request may need the dispatcher soon.
const FIXED_PAGE_HOT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);

#[derive(Clone, Copy, Debug)]
struct PendingFill {
    inode: u64,
    revoked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FixedPageDemand {
    Payload,
    Metadata,
}

pub(super) enum ReadProbe<'a, T> {
    Hit(T, std::time::Duration),
    Miss {
        ticket: Option<FillTicket<&'a Mutex<ReadCache>>>,
        window: Option<u32>,
        recent_fixed_demand: Option<FixedPageDemand>,
    },
}

/// Move-only custody of one slot. Revocation keeps the slot occupied until
/// this request finishes or drops it. A late reply cannot reuse another slot.
pub(super) struct FillTicket<C: Borrow<Mutex<ReadCache>>> {
    cache: C,
    slot: Option<usize>,
}

#[derive(Clone, Copy)]
enum FillShape {
    Complete,
    Window(u32),
    #[cfg(test)]
    Forward(u32),
    EofTail(u32),
}

impl FillShape {
    fn page(self) -> Option<u32> {
        match self {
            Self::Complete => None,
            Self::Window(page) | Self::EofTail(page) => Some(page),
            #[cfg(test)]
            Self::Forward(page) => Some(page),
        }
    }
}

impl<C: Borrow<Mutex<ReadCache>>> FillTicket<C> {
    fn resolve(&mut self, apply: impl FnOnce(&mut ReadCache, u64)) {
        let Some(slot) = self.slot.take() else { return };
        let Ok(mut cache) = self.cache.borrow().lock() else { return };
        if let Some(fill) = cache.pending_fills[slot].take().filter(|pending| !pending.revoked) {
            apply(&mut cache, fill.inode);
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn install_hosted(mut self, window: Option<u32>, result: &tidefs_local_filesystem::HostedReadData) {
        let shape = window.map_or(FillShape::Complete, FillShape::Window);
        self.resolve(|cache, ino| cache.admit(ino, shape, result.bytes(), LIVE_HISTORY_TAG, Some(result)));
    }

    pub(super) fn install(mut self, window: Option<u32>, data: &[u8]) {
        let shape = window.map_or(FillShape::Complete, FillShape::Window);
        self.resolve(|cache, ino| cache.fill_shape(ino, shape, data, LIVE_HISTORY_TAG));
    }

    // Take the wider fill only with spare local credit. On refusal, the
    // demanded page still follows the ordinary replacement policy.
    #[cfg(test)]
    pub(super) fn install_forward(self, page: u32, data: &[u8]) {
        self.install_forward_with(page, data, ReadCache::prepare_payload);
    }

    #[cfg(test)]
    fn install_forward_with(
        mut self, page: u32, data: &[u8], prepare: impl FnOnce(&[u8]) -> Option<Box<[u8]>>,
    ) {
        let Some(slot) = self.slot.take() else { return };
        let Ok(mut cache) = self.cache.borrow().lock() else { return };
        if let Some(pending) = cache.pending_fills[slot].take().filter(|pending| !pending.revoked) {
            #[cfg(target_os = "linux")]
            if cache.hosted.is_some() {
                // Only retain the demand window; do not copy lookahead or
                // form an unchargeable packed shape.
                if let Some(window) = data.get(..PAGE_BYTES) {
                    cache.fill_shape(pending.inode, FillShape::Window(page), window, LIVE_HISTORY_TAG);
                }
                return;
            }
            let shape = FillShape::Window(page);
            let len = cache.try_insert_forward(pending.inode, page, data, prepare);
            let stats = &mut cache.stats;
            stats.forward_fill_attempts = stats.forward_fill_attempts.saturating_add(1);
            stats.forward_extra_offered_bytes = stats.forward_extra_offered_bytes
                .saturating_add((data.len() - PAGE_BYTES) as u64);
            if let Some(len) = len {
                stats.forward_extra_retained_bytes = stats.forward_extra_retained_bytes
                    .saturating_add((len - PAGE_BYTES) as u64);
                cache.record_fill(pending.inode, shape, len, FillFunding::Local);
            } else {
                stats.forward_fill_fallbacks = stats.forward_fill_fallbacks.saturating_add(1);
                cache.fill_shape(pending.inode, shape, &data[..PAGE_BYTES], LIVE_HISTORY_TAG);
            }
        }
    }

    // Only the size observed with these bytes can prove a short EOF.
    pub(super) fn install_eof_tail(
        mut self, page: u32, requested: u32, visible_size: Option<u64>, data: &[u8],
    ) {
        let len = data.len() as u64;
        if page != 0 && u64::from(requested) == WINDOW_UNIT && len != 0 && len < WINDOW_UNIT
            && visible_size == Some(u64::from(page) * WINDOW_UNIT + len)
        {
            self.resolve(|cache, ino| cache.fill_shape(ino, FillShape::EofTail(page), data, LIVE_HISTORY_TAG));
        }
    }

}

impl<'a> FillTicket<&'a Mutex<ReadCache>> {
    pub(super) fn into_owned(mut self, cache: &Arc<Mutex<ReadCache>>) -> FillTicket<Arc<Mutex<ReadCache>>> {
        assert!(std::ptr::eq(self.cache, Arc::as_ptr(cache)));
        FillTicket { cache: Arc::clone(cache), slot: self.slot.take() }
    }

    #[cfg(test)]
    pub(super) fn reserve(cache: &'a Mutex<ReadCache>, inode: u64) -> Option<Self> {
        let slot = cache.lock().ok()?.reserve_fill(inode)?;
        Some(Self { cache, slot: Some(slot) })
    }

    #[cfg(test)]
    pub(super) fn is_live(&self) -> bool {
        self.slot.is_some_and(|i| {
            self.cache.lock().unwrap().pending_fills[i].is_some_and(|pending| !pending.revoked)
        })
    }
}

impl<C: Borrow<Mutex<ReadCache>>> Drop for FillTicket<C> {
    fn drop(&mut self) {
        self.resolve(|_, _| ());
    }
}

/// Reason a read uses the ordinary inline path instead of a worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FixedReadRefusal {
    /// The request, view, or executor cannot use pinned worker dispatch.
    Unavailable,
    /// The Pool or host has no usable optional worker configuration.
    #[cfg(test)]
    WorkerUnconfigured,
    /// The Pool's optional worker credit was unavailable.
    #[cfg(test)]
    PoolWorkerCredit,
    /// The host could not admit the optional worker.
    #[cfg(test)]
    HostWorkerCredit,
}

/// Pending completions, not retained payload fills. An interrupted read
/// holds this gauge until its terminal record or teardown.
pub(super) struct PendingFixedRead(Arc<Mutex<ReadCache>>);

impl PendingFixedRead {
    pub(super) fn start(cache: Arc<Mutex<ReadCache>>, metadata_dependent: bool) -> Self {
        if let Ok(mut state) = cache.lock() {
            state.fixed_reads_pending += 1;
            state.stats.fixed_reads_deferred = state.stats.fixed_reads_deferred.saturating_add(1);
            if metadata_dependent {
                state.stats.fixed_reads_deferred_metadata = state.stats.fixed_reads_deferred_metadata.saturating_add(1);
            }
        }
        Self(cache)
    }
}

impl Drop for PendingFixedRead {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            state.fixed_reads_pending -= 1;
        }
    }
}

/// Bounded non-authoritative clock cache keyed by inode ID.
///
/// Each inode holds a whole file or verified windows at one generation.
/// Writes, truncates, and other content-modifying operations invalidate
/// the corresponding cache entry and revoke its delayed fills.
///
/// The cache enforces a byte-size limit (`max_bytes`) on total cached data,
/// evicting older entries that have not been reused. An entry larger than the
/// byte limit is not cached at all — it would displace all other entries.
///
/// The cache is non-authoritative: the backing filesystem is the source of
/// truth.  Cache entries only accelerate repeated reads.
#[derive(Debug)]
pub struct ReadCache {
    #[cfg(target_os = "linux")]
    hosted: Option<Box<hosted::Hosted>>,
    pending_fills: [Option<PendingFill>; FILL_TICKET_CAPACITY],
    fixed_reads_pending: u8,
    fixed_page_hit: Option<std::time::Instant>,
    fixed_metadata_reply: Option<(u64, std::time::Instant)>,
    data: Entries,
    order: VecDeque<u64>,
    bound: usize,
    max_bytes: usize,
    current_bytes: usize,
    // At most one adjacent pair shifted since its last hit.
    shifted_pair: Option<u64>,
    pressure: Option<Weak<Mutex<dyn PoolVictims + Send>>>,
    denied: RefusalHistory,
    hot_scan: HotScan,
    // New whole files at the back since the clock last reached a new fill.
    recent_fills: usize,
    file_returns: Option<FileReturns>,
    window_misses: [Option<WindowMiss>; WINDOW_HINTS],
    summaries: [Option<WindowSummary>; WINDOW_SUMMARIES],
    next_candidate: usize,
    budget: Option<ReadCacheBudget>,
    stats: ReadCacheStats,
}

// Written under the existing adapter lock. Only status and unmount combine
// mounts, so independent readers never contend on a Pool-wide counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ReadCacheStats {
    hits: u64,
    misses: u64,
    fill_tickets_full: u64,
    fill_tickets_revoked: u64,
    fixed_reads_deferred: u64,
    fixed_reads_deferred_metadata: u64,
    fixed_reads_inline_busy: u64,
    fixed_reads_inline_unavailable: u64,
    fixed_reads_inline_pool_credit: u64,
    fixed_reads_inline_host_credit: u64,
    fixed_reads_inline_unconfigured: u64,
    hit_probe_ns: u64,
    miss_probe_ns: u64,
    hit_bytes: u64,
    miss_requested_bytes: u64,
    fills: u64,
    fill_bytes: u64,
    refused_fills: u64,
    scan_bypasses: u64,
    scan_bypassed_fill_bytes: u64,
    // Net ordinary refill growth denied before any sibling retry.
    refill_budget_denied_bytes: u64,
    // Requester side of ordinary refills denied net growth. Count each
    // grant at transfer, not by the size of the donor's discarded entry.
    pressure_deferrals: u64,
    refusal_history_losses: u64,
    pressure_retry_failures: u64,
    sibling_grants: u64,
    sibling_grant_bytes: u64,
    slot_expansions: u64,
    slot_fallbacks: u64,
    file_history_losses: u64,
    evictions: u64,
    evicted_bytes: u64,
    sibling_evictions: u64,
    invalidations: u64,
    // Entry storage (including packed bitmaps), excluding map and queue capacity.
    invalidated_bytes: u64,
    // Subsets of the counters above. Classify by the resident copy, not
    // by the requested offset: a window can start at zero.
    window_hits: u64,
    window_hit_bytes: u64,
    window_fills: u64,
    window_fill_bytes: u64,
    window_refused_fills: u64,
    // Failed extensions at the mount byte limit, before governor admission.
    window_local_room_refusals: u64,
    // Wider fill decisions only; only bytes beyond the demanded page.
    forward_fill_attempts: u64,
    forward_fill_fallbacks: u64,
    forward_extra_offered_bytes: u64,
    forward_extra_retained_bytes: u64,
    forward_extra_pages_first_hit: u64,
    // Misses that found demand history, and fills that replaced a
    // distinct third window. A history match supplies no payload.
    window_history_misses: u64,
    window_displacements: u64,
    // Misses only. Summary replacement never discards resident bytes.
    window_summary_repeats: u64,
    window_summary_replacements: u64,
    // Gross charge released by partial reclamation, including the bitmap.
    window_trims: u64,
    window_trim_bytes: u64,
    // Accepted overwrites that copy at least one resident byte, and only
    // those copied bytes. Neither measure is a hit, fill, or charge.
    window_refreshes: u64,
    window_refresh_bytes: u64,
    file_refreshes: u64,
    file_refresh_bytes: u64,
}

impl ReadCacheStats {
    pub(crate) fn plus(self, other: Self) -> Self {
        Self {
            hits: self.hits.saturating_add(other.hits),
            misses: self.misses.saturating_add(other.misses),
            fill_tickets_full: self.fill_tickets_full.saturating_add(other.fill_tickets_full),
            fill_tickets_revoked: self.fill_tickets_revoked.saturating_add(other.fill_tickets_revoked),
            fixed_reads_deferred: self.fixed_reads_deferred.saturating_add(other.fixed_reads_deferred),
            fixed_reads_deferred_metadata: self.fixed_reads_deferred_metadata.saturating_add(other.fixed_reads_deferred_metadata),
            fixed_reads_inline_busy: self.fixed_reads_inline_busy.saturating_add(other.fixed_reads_inline_busy),
            fixed_reads_inline_unavailable: self.fixed_reads_inline_unavailable.saturating_add(other.fixed_reads_inline_unavailable),
            fixed_reads_inline_pool_credit: self.fixed_reads_inline_pool_credit.saturating_add(other.fixed_reads_inline_pool_credit),
            fixed_reads_inline_host_credit: self.fixed_reads_inline_host_credit.saturating_add(other.fixed_reads_inline_host_credit),
            fixed_reads_inline_unconfigured: self.fixed_reads_inline_unconfigured.saturating_add(other.fixed_reads_inline_unconfigured),
            hit_probe_ns: self.hit_probe_ns.saturating_add(other.hit_probe_ns),
            miss_probe_ns: self.miss_probe_ns.saturating_add(other.miss_probe_ns),
            hit_bytes: self.hit_bytes.saturating_add(other.hit_bytes),
            miss_requested_bytes: self.miss_requested_bytes.saturating_add(other.miss_requested_bytes),
            fills: self.fills.saturating_add(other.fills),
            fill_bytes: self.fill_bytes.saturating_add(other.fill_bytes),
            refused_fills: self.refused_fills.saturating_add(other.refused_fills),
            scan_bypasses: self.scan_bypasses.saturating_add(other.scan_bypasses),
            scan_bypassed_fill_bytes: self.scan_bypassed_fill_bytes.saturating_add(other.scan_bypassed_fill_bytes),
            refill_budget_denied_bytes: self.refill_budget_denied_bytes.saturating_add(other.refill_budget_denied_bytes),
            pressure_deferrals: self.pressure_deferrals.saturating_add(other.pressure_deferrals),
            refusal_history_losses: self.refusal_history_losses.saturating_add(other.refusal_history_losses),
            pressure_retry_failures: self.pressure_retry_failures.saturating_add(other.pressure_retry_failures),
            sibling_grants: self.sibling_grants.saturating_add(other.sibling_grants),
            sibling_grant_bytes: self.sibling_grant_bytes.saturating_add(other.sibling_grant_bytes),
            slot_expansions: self.slot_expansions.saturating_add(other.slot_expansions),
            slot_fallbacks: self.slot_fallbacks.saturating_add(other.slot_fallbacks),
            file_history_losses: self.file_history_losses.saturating_add(other.file_history_losses),
            evictions: self.evictions.saturating_add(other.evictions),
            evicted_bytes: self.evicted_bytes.saturating_add(other.evicted_bytes),
            sibling_evictions: self.sibling_evictions.saturating_add(other.sibling_evictions),
            invalidations: self.invalidations.saturating_add(other.invalidations),
            invalidated_bytes: self.invalidated_bytes.saturating_add(other.invalidated_bytes),
            window_hits: self.window_hits.saturating_add(other.window_hits),
            window_hit_bytes: self.window_hit_bytes.saturating_add(other.window_hit_bytes),
            window_fills: self.window_fills.saturating_add(other.window_fills),
            window_fill_bytes: self.window_fill_bytes.saturating_add(other.window_fill_bytes),
            window_refused_fills: self.window_refused_fills.saturating_add(other.window_refused_fills),
            window_local_room_refusals: self.window_local_room_refusals.saturating_add(other.window_local_room_refusals),
            forward_fill_attempts: self.forward_fill_attempts.saturating_add(other.forward_fill_attempts),
            forward_fill_fallbacks: self.forward_fill_fallbacks.saturating_add(other.forward_fill_fallbacks),
            forward_extra_offered_bytes: self.forward_extra_offered_bytes.saturating_add(other.forward_extra_offered_bytes),
            forward_extra_retained_bytes: self.forward_extra_retained_bytes.saturating_add(other.forward_extra_retained_bytes),
            forward_extra_pages_first_hit: self.forward_extra_pages_first_hit.saturating_add(other.forward_extra_pages_first_hit),
            window_history_misses: self.window_history_misses.saturating_add(other.window_history_misses),
            window_displacements: self.window_displacements.saturating_add(other.window_displacements),
            window_summary_repeats: self.window_summary_repeats.saturating_add(other.window_summary_repeats),
            window_summary_replacements: self.window_summary_replacements.saturating_add(other.window_summary_replacements),
            window_trims: self.window_trims.saturating_add(other.window_trims),
            window_trim_bytes: self.window_trim_bytes.saturating_add(other.window_trim_bytes),
            window_refreshes: self.window_refreshes.saturating_add(other.window_refreshes),
            window_refresh_bytes: self.window_refresh_bytes.saturating_add(other.window_refresh_bytes),
            file_refreshes: self.file_refreshes.saturating_add(other.file_refreshes),
            file_refresh_bytes: self.file_refresh_bytes.saturating_add(other.file_refresh_bytes),
        }
    }
}

impl fmt::Display for ReadCacheStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hits={} misses={} hit_bytes={} miss_requested_bytes={} fills={} fill_bytes={} refused_fills={} evictions={} evicted_bytes={} sibling_evictions={} invalidations={} invalidated_bytes={}",
            self.hits, self.misses, self.hit_bytes, self.miss_requested_bytes, self.fills, self.fill_bytes,
            self.refused_fills, self.evictions, self.evicted_bytes, self.sibling_evictions, self.invalidations, self.invalidated_bytes)?;
        write!(f, " window_hits={} window_hit_bytes={} window_fills={} window_fill_bytes={} window_refused_fills={} window_local_room_refusals={}",
            self.window_hits, self.window_hit_bytes, self.window_fills, self.window_fill_bytes,
            self.window_refused_fills, self.window_local_room_refusals)?;
        write!(f, " forward_fill_attempts={} forward_fill_fallbacks={} forward_extra_offered_bytes={} forward_extra_retained_bytes={}",
            self.forward_fill_attempts, self.forward_fill_fallbacks,
            self.forward_extra_offered_bytes, self.forward_extra_retained_bytes)?;
        write!(f, " forward_extra_pages_first_hit={}", self.forward_extra_pages_first_hit)?;
        write!(f, " window_history_misses={} window_displacements={}",
            self.window_history_misses, self.window_displacements)?;
        write!(f, " fill_tickets_full={} fill_tickets_revoked={}", self.fill_tickets_full, self.fill_tickets_revoked)?;
        write!(f, " fixed_reads_deferred={} fixed_reads_deferred_metadata={} fixed_reads_inline_busy={} fixed_reads_inline_unavailable={}",
            self.fixed_reads_deferred, self.fixed_reads_deferred_metadata, self.fixed_reads_inline_busy, self.fixed_reads_inline_unavailable)?;
        write!(f, " fixed_reads_inline_pool_credit={} fixed_reads_inline_host_credit={} fixed_reads_inline_unconfigured={}",
            self.fixed_reads_inline_pool_credit, self.fixed_reads_inline_host_credit, self.fixed_reads_inline_unconfigured)?;
        write!(f, " hit_probe_ns={} miss_probe_ns={}", self.hit_probe_ns, self.miss_probe_ns)?;
        write!(f, " window_trims={} window_trim_bytes={}", self.window_trims, self.window_trim_bytes)?;
        write!(f, " window_refreshes={} window_refresh_bytes={}", self.window_refreshes, self.window_refresh_bytes)?;
        write!(f, " file_refreshes={} file_refresh_bytes={}", self.file_refreshes, self.file_refresh_bytes)?;
        write!(f, " window_summary_repeats={} window_summary_replacements={}",
            self.window_summary_repeats, self.window_summary_replacements)?;
        write!(f, " scan_bypasses={} scan_bypassed_fill_bytes={}", self.scan_bypasses, self.scan_bypassed_fill_bytes)?;
        write!(f, " refill_budget_denied_bytes={}", self.refill_budget_denied_bytes)?;
        write!(f, " slot_expansions={} slot_fallbacks={} file_history_losses={}",
            self.slot_expansions, self.slot_fallbacks, self.file_history_losses)?;
        write!(f, " refusal_history_losses={}", self.refusal_history_losses)?;
        write!(f, " pressure_deferrals={} pressure_retry_failures={} sibling_grants={} sibling_grant_bytes={}",
            self.pressure_deferrals, self.pressure_retry_failures, self.sibling_grants, self.sibling_grant_bytes)
    }
}

/// Fixed read state can exist before the first charged fill.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ReadCacheHistory {
    pending_fills: u64,
    fixed_reads_pending: u64,
    detailed_files: u64,
    summary_files: u64,
    summary_slots: u64,
    summary_capacity: u64,
    refused_files: u64,
    refused_windows: u64,
    refusal_groups: u64,
    refusal_capacity: u64,
}

impl fmt::Display for ReadCacheHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "detailed_files={} summary_files={} summary_slots={} summary_capacity={}",
            self.detailed_files, self.summary_files, self.summary_slots, self.summary_capacity)?;
        write!(f, " pending_fills={} fixed_reads_pending={}", self.pending_fills, self.fixed_reads_pending)?;
        write!(f, " refused_files={} refused_windows={} refusal_groups={} refusal_capacity={}",
            self.refused_files, self.refused_windows, self.refusal_groups, self.refusal_capacity)
    }
}

/// A live gauge. Neither payloads nor tables survive in the retired total.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub(crate) struct ReadCacheResidency {
    whole_files: u64,
    whole_file_bytes: u64,
    zero_files: u64,
    zero_file_logical_bytes: u64,
    windows: u64,
    window_bytes: u64,
    large_windows: u64,
    large_window_bytes: u64,
    one_window_entries: u64,
    two_window_entries: u64,
    three_window_entries: u64,
    cluster_entries: u64,
    cluster_windows: u64,
    zero_chance_bytes: u64,
    one_chance_bytes: u64,
    two_chance_bytes: u64,
    table_bytes: u64,
}

impl fmt::Display for ReadCacheResidency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "whole_files={} whole_file_bytes={} windows={} window_bytes={} table_bytes={}",
            self.whole_files, self.whole_file_bytes, self.windows, self.window_bytes, self.table_bytes
        )?;
        write!(
            f,
            " zero_chance_bytes={} one_chance_bytes={} two_chance_bytes={}",
            self.zero_chance_bytes, self.one_chance_bytes, self.two_chance_bytes
        )?;
        write!(
            f,
            " one_window_entries={} two_window_entries={} three_window_entries={}",
            self.one_window_entries, self.two_window_entries, self.three_window_entries
        )?;
        write!(f, " cluster_entries={} cluster_windows={}", self.cluster_entries, self.cluster_windows)?;
        write!(f, " large_windows={} large_window_bytes={}", self.large_windows, self.large_window_bytes)?;
        write!(f, " zero_files={} zero_file_logical_bytes={}", self.zero_files, self.zero_file_logical_bytes)
    }
}

// Aggregate live mounts after releasing each adapter lock.
#[derive(Default)]
pub(crate) struct ReadCacheReport {
    pub(crate) pool: ReadCacheSample,
    pub(crate) by_dataset: std::collections::BTreeMap<[u8; 16], ReadCacheSample>,
}

impl ReadCacheReport {
    pub(crate) fn include(&mut self, mount: ReadCacheSample) {
        if let Some(key) = mount.dataset {
            self.by_dataset.entry(*key.as_bytes()).or_default().include(mount);
        }
        self.pool.include(mount);
    }

    // The governor returns sorted, positive charges. Classify both
    // uncharged sections against the same snapshot used for dataset rows.
    fn without_charge<'a>(
        &'a self,
        charges: &'a [tidefs_cache_core::governor::GovernorPartitionCharge],
    ) -> impl Iterator<Item = (BudgetPartitionKey, &'a ReadCacheSample)> + 'a {
        self.by_dataset.iter().filter_map(move |(key, sample)| {
            charges.binary_search_by(|row| row.partition.as_bytes().cmp(key))
                .is_err().then_some((BudgetPartitionKey::from_bytes(*key), sample))
        })
    }

    pub(crate) fn uncharged_history<'a>(
        &'a self,
        charges: &'a [tidefs_cache_core::governor::GovernorPartitionCharge],
    ) -> impl Iterator<Item = (BudgetPartitionKey, &'a ReadCacheSample)> + 'a {
        self.without_charge(charges).filter(|(_, sample)| sample.in_uncharged_history())
    }

    pub(crate) fn uncharged_activity<'a>(
        &'a self,
        charges: &'a [tidefs_cache_core::governor::GovernorPartitionCharge],
    ) -> impl Iterator<Item = (BudgetPartitionKey, &'a ReadCacheSample)> + 'a {
        self.without_charge(charges).filter(|(_, sample)| {
            !sample.in_uncharged_history() && sample.activity != ReadCacheStats::default()
        })
    }

    pub(crate) fn idle_datasets<'a>(
        &'a self,
        charges: &'a [tidefs_cache_core::governor::GovernorPartitionCharge],
    ) -> impl Iterator<Item = BudgetPartitionKey> + 'a {
        self.without_charge(charges).filter_map(|(key, sample)| {
            (!sample.in_uncharged_history() && sample.activity == ReadCacheStats::default())
                .then_some(key)
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ReadCacheSample {
    dataset: Option<BudgetPartitionKey>,
    pub(crate) activity: ReadCacheStats,
    pub(crate) residency: ReadCacheResidency,
    pub(crate) history: ReadCacheHistory,
}

impl ReadCacheSample {
    fn in_uncharged_history(&self) -> bool {
        let h = &self.history;
        let a = &self.activity;
        h.pending_fills != 0 || h.fixed_reads_pending != 0
            || h.detailed_files != 0 || h.summary_files != 0 || h.refusal_groups != 0
            || a.fixed_reads_deferred != 0 || a.fixed_reads_inline_busy != 0
            || a.fixed_reads_inline_unavailable != 0
    }

    fn include(&mut self, mount: Self) {
        self.dataset = None;
        self.activity = self.activity.plus(mount.activity);
        self.history.pending_fills += mount.history.pending_fills;
        self.history.fixed_reads_pending += mount.history.fixed_reads_pending;
        self.history.detailed_files += mount.history.detailed_files;
        self.history.summary_files += mount.history.summary_files;
        self.history.summary_slots += mount.history.summary_slots;
        self.history.summary_capacity += mount.history.summary_capacity;
        self.history.refused_files += mount.history.refused_files;
        self.history.refused_windows += mount.history.refused_windows;
        self.history.refusal_groups += mount.history.refusal_groups;
        self.history.refusal_capacity += mount.history.refusal_capacity;
        let now = &mut self.residency;
        now.whole_files += mount.residency.whole_files;
        now.whole_file_bytes += mount.residency.whole_file_bytes;
        now.zero_files += mount.residency.zero_files;
        now.zero_file_logical_bytes += mount.residency.zero_file_logical_bytes;
        now.windows += mount.residency.windows;
        now.window_bytes += mount.residency.window_bytes;
        now.large_windows += mount.residency.large_windows;
        now.large_window_bytes += mount.residency.large_window_bytes;
        now.one_window_entries += mount.residency.one_window_entries;
        now.two_window_entries += mount.residency.two_window_entries;
        now.three_window_entries += mount.residency.three_window_entries;
        now.cluster_entries += mount.residency.cluster_entries;
        now.cluster_windows += mount.residency.cluster_windows;
        now.table_bytes += mount.residency.table_bytes;
        now.zero_chance_bytes += mount.residency.zero_chance_bytes;
        now.one_chance_bytes += mount.residency.one_chance_bytes;
        now.two_chance_bytes += mount.residency.two_chance_bytes;
    }
}

type Entries = HashMap<u64, ReadCacheEntry, RandomState>;

// A privately allocated table does not belong to the cache until funded.
struct TableRefill {
    data: Option<Entries>,
    order: Option<VecDeque<u64>>,
    bytes: usize,
}

struct ReadCacheBudget(Governor, BudgetPartitionKey);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RefusedFill {
    ino: u64,
    generation: u64,
    window: Option<u32>,
    bytes: usize,
}

// A slot has 15 bytes after its range tag. Zero marks an empty size
// cell. Keep a full-width length when the file cannot be encoded exactly.
const SIZE_CELLS: usize = 15;
const SIZE_UNIT: usize = 512;

fn size_code(bytes: usize) -> Option<u8> {
    if bytes == 0 || !bytes.is_multiple_of(SIZE_UNIT) {
        return None;
    }
    u8::try_from(bytes / SIZE_UNIT).ok()
}

#[derive(Clone, Copy, Debug)]
enum RefusedRange {
    Files { bits: u32, bytes: usize },
    Sizes([u8; SIZE_CELLS]),
    Windows { bits: u32, page: u32, bytes: u32 },
    Offsets { pages: [u8; OFFSET_CELLS], bytes: u32 },
}

#[derive(Clone, Copy, Debug)]
struct RefusalGroup {
    first: u64,
    generation: u64,
    range: RefusedRange,
}

impl RefusalGroup {
    fn members(&self) -> u64 {
        match &self.range {
            RefusedRange::Windows { bits, .. } | RefusedRange::Files { bits, .. } => u64::from(bits.count_ones()),
            RefusedRange::Sizes(sizes) => sizes.iter().filter(|&&size| size != 0).count() as u64,
            RefusedRange::Offsets { pages, .. } => pages.iter().filter(|&&page| page != 0).count() as u64,
        }
    }

    fn new(key: RefusedFill) -> Option<Self> {
        let RefusedFill { ino, generation, window, bytes } = key;
        let bits = 1 << (ino % 32);
        let range = match window {
            // FUSE windows match a full u32 request. Never round a larger
            // length into evidence for a different request.
            Some(page) => RefusedRange::Windows { bits, page, bytes: u32::try_from(bytes).ok()? },
            None => RefusedRange::Files { bits, bytes },
        };
        Some(Self { first: ino - ino % 32, generation, range })
    }

    fn include_window(&mut self, ino: u64, page: u32, len: usize) -> bool {
        match &mut self.range {
            RefusedRange::Windows { bits, page: start, bytes } if *bytes as usize == len => {
                if *start == page {
                    if self.first != ino - ino % 32 {
                        return false;
                    }
                    *bits |= 1 << (ino % 32);
                    return true;
                }
                let Some((first, pages)) = offset_pair(self.first, *bits, *start, ino, page) else {
                    return false;
                };
                self.first = first;
                self.range = RefusedRange::Offsets { pages, bytes: *bytes };
            }
            RefusedRange::Offsets { pages, bytes } if *bytes as usize == len => {
                let index = ino % OFFSET_CELLS as u64;
                if self.first != ino - index || !(1..=255).contains(&page) {
                    return false;
                }
                pages[index as usize] = page as u8;
            }
            _ => return false,
        }
        true
    }

    fn include(&mut self, key: RefusedFill) -> bool {
        if self.generation != key.generation {
            return false;
        }
        if let Some(page) = key.window {
            return self.include_window(key.ino, page, key.bytes);
        }
        if let RefusedRange::Files { bits, bytes } = &mut self.range {
            if *bytes == key.bytes {
                if self.first != key.ino - key.ino % 32 {
                    return false;
                }
                *bits |= 1 << (key.ino % 32);
                return true;
            }
        }
        let Some(code) = size_code(key.bytes) else { return false };
        let index = key.ino % SIZE_CELLS as u64;
        let first = key.ino - index;
        match &mut self.range {
            RefusedRange::Sizes(sizes) if self.first == first => sizes[index as usize] = code,
            // Never break up a bitmap shared by equal-length files.
            RefusedRange::Files { bits, bytes } if bits.is_power_of_two() => {
                let Some(saved) = size_code(*bytes) else { return false };
                let ino = self.first + u64::from(bits.trailing_zeros());
                let Some(old) = ino.checked_sub(first) else { return false };
                if old >= SIZE_CELLS as u64 {
                    return false;
                }
                let mut sizes = [0; SIZE_CELLS];
                sizes[old as usize] = saved;
                sizes[index as usize] = code;
                self.first = first;
                self.range = RefusedRange::Sizes(sizes);
            }
            _ => return false,
        }
        true
    }

    fn get(&self, ino: u64) -> Option<RefusedFill> {
        let index = ino.checked_sub(self.first)?;
        let (window, bytes) = match self.range {
            RefusedRange::Windows { bits, page, bytes } if index < 32 && bits & (1 << index) != 0 => {
                (Some(page), bytes as usize)
            }
            RefusedRange::Offsets { pages, bytes } if index < OFFSET_CELLS as u64 && pages[index as usize] != 0 => {
                (Some(u32::from(pages[index as usize])), bytes as usize)
            }
            RefusedRange::Files { bits, bytes } if index < 32 && bits & (1 << index) != 0 => (None, bytes),
            RefusedRange::Sizes(sizes) if index < SIZE_CELLS as u64 && sizes[index as usize] != 0 => {
                (None, usize::from(sizes[index as usize]) * SIZE_UNIT)
            }
            _ => return None,
        };
        Some(RefusedFill { ino, generation: self.generation, window, bytes })
    }
}

enum FillFunding {
    Local,
    Sibling,
}

// None means the ordinary replacement path may try; Err preserves the slot.
fn local_extension(installed: Option<bool>) -> Result<Option<FillFunding>, ()> {
    match installed {
        None => Ok(None),
        Some(true) => Ok(Some(FillFunding::Local)),
        Some(false) => Err(()),
    }
}

#[derive(Debug, Default)]
struct RefusalHistory([Option<RefusalGroup>; 4]);

impl RefusalHistory {
    fn find(&self, ino: u64) -> Option<(usize, RefusedFill)> {
        self.0.iter().enumerate().find_map(|(i, row)| Some((i, row.as_ref()?.get(ino)?)))
    }

    fn record(&mut self, key: RefusedFill, losses: &mut u64) -> bool {
        if let Some((index, old)) = self.find(key.ino) {
            if old == key {
                self.0[..=index].rotate_right(1);
                return true;
            }
            // A change of range or generation cancels the previous refusal.
            self.remove(index, key.ino);
        }
        if let Some(index) = self.0.iter_mut().flatten().position(|group| group.include(key)) {
            self.0[..=index].rotate_right(1);
        } else {
            let Some(group) = RefusalGroup::new(key) else { return false };
            self.0.rotate_right(1);
            // The oldest group is now at the front. Count only live
            // requests displaced for space, after removing stale demand.
            if let Some(old) = self.0[0].replace(group) {
                *losses = losses.saturating_add(old.members());
            }
        }
        false
    }

    fn forget(&mut self, ino: u64) {
        if let Some((index, _)) = self.find(ino) {
            self.remove(index, ino);
        }
    }

    fn remove(&mut self, index: usize, ino: u64) {
        let group = self.0[index].as_mut().expect("found refusal");
        let offset = ino - group.first;
        let empty = match &mut group.range {
            RefusedRange::Windows { bits, .. } | RefusedRange::Files { bits, .. } => {
                *bits &= !(1 << offset);
                *bits == 0
            }
            RefusedRange::Offsets { pages, .. } => {
                pages[offset as usize] = 0;
                *pages == [0; OFFSET_CELLS]
            }
            RefusedRange::Sizes(sizes) => {
                sizes[offset as usize] = 0;
                *sizes == [0; SIZE_CELLS]
            }
        };
        if empty {
            self.0[index..].rotate_left(1);
            self.0[self.0.len() - 1] = None;
        }
    }

    fn after_fill(&mut self, ino: u64, funding: FillFunding) {
        match funding {
            FillFunding::Local => self.clear(),
            // A transfer covers one file. Other requests still need their
            // own exact repeat and a fresh donor check.
            FillFunding::Sibling => self.forget(ino),
        }
    }

    fn clear(&mut self) {
        if self.0[0].is_some() {
            self.0.fill(None);
        }
    }
}

/// The requesting mount has already priced its local replacements and tables.
#[derive(Clone, Copy)]
pub(crate) struct FundingRequest {
    pub(crate) recipient: BudgetPartitionKey,
    growth: usize,
    max_victim: usize,
}

/// The owner's live mount inventory. A miss may ask for credit, never data.
pub(crate) trait PoolVictims {
    fn try_fund(&mut self, request: FundingRequest) -> bool;
}

impl fmt::Debug for ReadCacheBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ReadCacheBudget").field(&self.1).finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CopyLayout {
    Complete,
    // No allocated payload. `page` holds the byte length, not an offset.
    CompleteZero,
    EofTail,
    // One full page and a short suffix. The higher range is the EOF tail.
    PageAndEofTail,
    Window,
    // Encode the preferred half in the layout byte, not a larger slot.
    PairPreferLower,
    PairPreferHigher,
    // One 4 KiB header, then one larger window at a nonzero file page.
    PageAndBody,
    // The last two distinct hit positions, newest first. The remaining
    // position is cold. All six orders fit in the existing layout byte.
    LowMiddle,
    MiddleLow,
    LowHigh,
    HighLow,
    MiddleHigh,
    HighMiddle,
    // Four to 128 equal windows followed by a paid presence bitmap.
    Cluster,
    // One 4 KiB header, then at least two aligned larger body windows.
    PageAndCluster,
}

impl CopyLayout {
    fn whole(self) -> bool {
        matches!(self, Self::Complete | Self::CompleteZero)
    }

    fn clustered(self) -> bool {
        matches!(self, Self::Cluster | Self::PageAndCluster)
    }

    fn has_page_prefix(self) -> bool {
        matches!(self, Self::PageAndBody | Self::PageAndCluster)
    }

    fn triple_order(self) -> Option<[usize; 3]> {
        Some(match self {
            Self::LowMiddle => [0, 1, 2],
            Self::MiddleLow => [1, 0, 2],
            Self::LowHigh => [0, 2, 1],
            Self::HighLow => [2, 0, 1],
            Self::MiddleHigh => [1, 2, 0],
            Self::HighMiddle => [2, 1, 0],
            _ => return None,
        })
    }

    fn triple(cold: usize, prefer_lower: bool) -> Self {
        match (cold, prefer_lower) {
            (0, true) => Self::MiddleHigh,
            (0, false) => Self::HighMiddle,
            (1, true) => Self::LowHigh,
            (1, false) => Self::HighLow,
            (_, true) => Self::LowMiddle,
            (_, false) => Self::MiddleLow,
        }
    }

    fn promote(self, slot: usize) -> Self {
        let Some([hot, warm, cold]) = self.triple_order() else { return self; };
        if slot == hot {
            self
        } else {
            Self::triple(if slot == warm { cold } else { warm }, slot < hot)
        }
    }

    fn paired(self) -> bool {
        matches!(self, Self::PairPreferLower | Self::PairPreferHigher)
    }

    fn pair(prefer_lower: bool) -> Self {
        if prefer_lower { Self::PairPreferLower } else { Self::PairPreferHigher }
    }
}

// A zero distance is unambiguous: disjoint ranges cannot start on the
// same page. Reserve it for headers so they can pair with any body page.
fn pair_distance(a: u32, b: u32, len: u64) -> Option<u16> {
    let distance = a.abs_diff(b);
    if len == 0 || u64::from(distance) * WINDOW_UNIT < len {
        None
    } else if a == 0 || b == 0 {
        Some(0)
    } else {
        u16::try_from(distance).ok()
    }
}

#[derive(Debug)]
struct ReadCacheEntry {
    bytes: Box<[u8]>,
    generation: u64,
    // Pairs store [lower | higher] in file order. Keep the higher page
    // and the distance back to the lower one in the original slot.
    page: u32,
    // In a single Window, zero means untracked. Otherwise the low bits
    // mark untouched extra pages of a forward fill. Layout changes write
    // their own distances or positions over these bits.
    back_pages: u16,
    layout: CopyLayout,
    chances: u8,
}

impl ReadCacheEntry {
    fn whole_bytes(&self) -> Option<&[u8]> {
        match self.layout {
            CopyLayout::Complete => Some(&self.bytes),
            CopyLayout::CompleteZero => Some(&WHOLE_FILE_ZEROS[..self.page as usize]),
            _ => None,
        }
    }

    fn lower_page(&self) -> Option<u32> {
        if self.back_pages == 0 {
            Some(0)
        } else {
            self.page.checked_sub(u32::from(self.back_pages))
        }
    }

    // Pack the two distances in the same space as a pair's back_pages.
    // Return the new highest page, packed gaps and byte insertion point.
    fn triple_plan(low: u32, high: u32, page: u32, len: usize) -> Option<(u32, u16, usize)> {
        let (a, b, c, at) = if page < low {
            (page, low, high, 0)
        } else if page < high {
            (low, page, high, len)
        } else {
            (low, high, page, 2 * len)
        };
        let left = u8::try_from(b - a).ok()?;
        let right = u8::try_from(c - b).ok()?;
        if (a == 0 && packed_stride(len).is_none()) || u64::from(left.min(right)) * WINDOW_UNIT < len as u64 {
            return None;
        }
        Some((c, u16::from_be_bytes([left, right]), at))
    }

    fn triple_pages(&self) -> Option<[u32; 3]> {
        let [left, right] = self.back_pages.to_be_bytes();
        let middle = self.page.checked_sub(u32::from(right))?;
        Some([middle.checked_sub(u32::from(left))?, middle, self.page])
    }

    // Cluster payloads contain whole pages followed by an 8- or 16-byte
    // bitmap. A triple has no tail. Appends need not shift the prefix.
    fn bitmap_bytes(&self) -> usize {
        self.bytes.len() % PAGE_BYTES
    }

    fn cluster_mask(&self) -> u128 {
        let tail = &self.bytes[self.bytes.len() - self.bitmap_bytes()..];
        if let Ok(short) = tail.try_into() {
            u128::from(u64::from_le_bytes(short))
        } else {
            u128::from_le_bytes(tail.try_into().expect("wide cluster bitmap"))
        }
    }

    fn prefix_bytes(&self) -> usize {
        if self.layout.has_page_prefix() { PAGE_BYTES } else { 0 }
    }

    fn cluster_width(&self, mask: u128) -> usize {
        let payload = self.bytes.len() - self.bitmap_bytes() - self.prefix_bytes();
        let count = mask.count_ones() as usize;
        if payload == count * PAGE_BYTES { PAGE_BYTES } else { payload / count }
    }

    // The rank of a window among the set bits is its packed position.
    fn cluster_rank(mask: u128, bit: u128, width: usize) -> usize {
        (mask & (bit - 1)).count_ones() as usize * width
    }

    // A complete copy owns exactly the old file extent. Check the stored
    // extent as well as the adapter's in-file write guard. Never clip a
    // complete copy: it would still advertise the old EOF on a hit.
    fn refresh_complete(&mut self, start: u64, data: &[u8]) -> Option<usize> {
        if data.is_empty() || data.len() > MAX_OVERWRITE_REFRESH {
            return None;
        }
        let start = usize::try_from(start).ok()?;
        let end = start.checked_add(data.len())?;
        self.bytes.get_mut(start..end)?.copy_from_slice(data);
        Some(data.len())
    }

    // Refresh only the resident header and occupied body bytes. The bitmap
    // and its rank order do not change; neither layout represents EOF.
    fn refresh_cluster(&mut self, start: u64, data: &[u8]) -> Option<usize> {
        let end = start.checked_add(data.len() as u64)?;
        if !self.layout.clustered() || data.is_empty() {
            return None;
        }
        let prefix = self.prefix_bytes();
        let mut copied = end.min(prefix as u64).saturating_sub(start) as usize;
        if copied != 0 {
            if data.len() > MAX_OVERWRITE_REFRESH {
                return None;
            }
            let at = start as usize;
            self.bytes[at..at + copied].copy_from_slice(&data[..copied]);
        }
        let base = u64::from(self.page) * WINDOW_UNIT;
        if end <= base {
            return Some(copied);
        }
        let mask = self.cluster_mask();
        let width = self.cluster_width(mask);
        let first = start.saturating_sub(base) / width as u64;
        if first >= u64::from(u128::BITS) {
            return Some(copied);
        }
        let last = ((end - 1 - base) / width as u64).min(u64::from(u128::BITS - 1));
        let below_last = u128::MAX >> (u64::from(u128::BITS - 1) - last);
        let at_or_above_first = u128::MAX << first;
        let mut affected = mask & below_last & at_or_above_first;
        if affected == 0 {
            return Some(copied);
        }
        if data.len() > MAX_OVERWRITE_REFRESH {
            return None;
        }
        while affected != 0 {
            let slot = affected.trailing_zeros();
            let bit = 1_u128 << slot;
            let window = base + u64::from(slot) * width as u64;
            let lo = window.max(start);
            let hi = (window + width as u64).min(end);
            let from = (lo - start) as usize;
            let at = prefix + Self::cluster_rank(mask, bit, width) + (lo - window) as usize;
            let len = (hi - lo) as usize;
            self.bytes[at..at + len].copy_from_slice(&data[from..from + len]);
            copied += len;
            affected &= affected - 1;
        }
        Some(copied)
    }

    fn cluster_source(&self, offset: u64) -> Option<(u64, &[u8], usize)> {
        // A naturally aligned larger body cannot touch the first page.
        // The header has no bitmap position or body preference.
        if self.layout == CopyLayout::PageAndCluster && offset < WINDOW_UNIT {
            return Some((0, &self.bytes[..PAGE_BYTES], u128::BITS as usize));
        }
        let mask = self.cluster_mask();
        let width = self.cluster_width(mask);
        let base = u64::from(self.page) * WINDOW_UNIT;
        let slot = u32::try_from(offset.checked_sub(base)? >> width.trailing_zeros()).ok()?;
        let bit = 1_u128.checked_shl(slot)?;
        let run = (mask >> slot).trailing_ones() as usize;
        if run == 0 {
            return None;
        }
        let at = self.prefix_bytes() + Self::cluster_rank(mask, bit, width);
        let start = base + u64::from(slot) * width as u64;
        Some((start, &self.bytes[at..at + run * width], slot as usize))
    }

    // Work in window indices until publication. Reject an unaligned or
    // different-sized fill before it can change the meaning of any bit.
    fn cluster_parts(&self, page: u32, width: usize) -> Option<(u32, u128, u16)> {
        let stride = packed_stride(width)?;
        if !page.is_multiple_of(stride) || (page == 0 && self.layout.has_page_prefix()) {
            return None;
        }
        let index = page / stride;
        if self.layout == CopyLayout::PageAndBody {
            if self.bytes.len() != PAGE_BYTES + width || !self.page.is_multiple_of(stride) {
                return None;
            }
            let base = page.min(self.page);
            let old = (self.page - base) / stride;
            let incoming = (page - base) / stride;
            if old.max(incoming) >= u128::BITS {
                return None;
            }
            let slots = u16::from_be_bytes([old as u8, incoming as u8]);
            return Some((base, 1_u128 << old, slots));
        }
        if self.layout.clustered() {
            let old = self.cluster_mask();
            if self.cluster_width(old) != width {
                return None;
            }
            // Replacement can leave a gap before the lowest stored window.
            let first = old.trailing_zeros();
            let origin = self.page / stride;
            let (base, mask) = shift_span(origin + first, old >> first, index);
            if mask.count_ones() != old.count_ones() {
                return None;
            }
            let slots = self.back_pages.to_be_bytes().map(|slot| {
                (origin + u32::from(slot) - base) as u8
            });
            return Some((base * stride, mask, u16::from_be_bytes(slots)));
        }
        if self.bytes.len() != 3 * width {
            return None;
        }
        let [hot, warm, _] = self.layout.triple_order()?;
        let pages = self.triple_pages()?;
        if pages.iter().any(|p| !p.is_multiple_of(stride)) {
            return None;
        }
        let base = pages[0].min(page);
        if (pages[2].max(page) - base) / stride >= u128::BITS {
            return None;
        }
        let slots = pages.map(|p| ((p - base) / stride) as u8);
        let mask = slots.iter().fold(0_u128, |bits, &slot| bits | (1 << slot));
        Some((base, mask, u16::from_be_bytes([slots[hot], slots[warm]])))
    }

    // A header can arrive after the body group. Preserve every body
    // position and its preference, including a sparse pair or triple.
    fn bodies_for_header(&self) -> Option<(u32, u128, u16)> {
        if self.layout == CopyLayout::Cluster {
            let mask = self.cluster_mask();
            return (self.page != 0 && self.cluster_width(mask) > PAGE_BYTES)
                .then_some((self.page, mask, self.back_pages));
        }
        if self.layout.paired() {
            let width = self.bytes.len() / 2;
            let stride = packed_stride(width)?;
            let low = self.lower_page()?;
            if stride == 1 || low == 0 || !low.is_multiple_of(stride) || !self.page.is_multiple_of(stride) {
                return None;
            }
            let high = (self.page - low) / stride;
            let mask = 1 | 1_u128.checked_shl(high)?;
            let slots = if self.layout == CopyLayout::PairPreferLower { [0, high as u8] } else { [high as u8, 0] };
            return Some((low, mask, u16::from_be_bytes(slots)));
        }
        let width = self.bytes.len() / 3;
        if width <= PAGE_BYTES || self.layout.triple_order().is_none() {
            return None;
        }
        self.cluster_parts(self.page, width).filter(|(base, _, _)| *base != 0)
    }

    // Growth consumes only fresh credit. Leave the old entry and its two
    // preferred windows intact on refusal, including allocation failure.
    fn grow_cluster(
        &mut self, page: u32, data: &[u8], room: usize, budget: Option<&ReadCacheBudget>,
    ) -> Option<usize> {
        let width = data.len();
        let attach = page == 0 && width == PAGE_BYTES && self.bytes.len() > 3 * PAGE_BYTES
            && !self.layout.has_page_prefix();
        let header = if attach { self.bodies_for_header() } else { None };
        let (base, next, preferred, at, layout) = if let Some((base, mask, slots)) = header {
            (base, mask, slots, 0, CopyLayout::PageAndCluster)
        } else {
            let (base, mask, preferred) = self.cluster_parts(page, width)?;
            let stride = (width / PAGE_BYTES) as u32;
            let bit = 1_u128 << ((page - base) / stride);
            if mask & bit != 0 {
                return None;
            }
            let at = self.prefix_bytes() + Self::cluster_rank(mask, bit, width);
            let layout = if self.layout.has_page_prefix() { CopyLayout::PageAndCluster } else { CopyLayout::Cluster };
            (base, mask | bit, preferred, at, layout)
        };
        let old_tail = self.bitmap_bytes();
        let payload = self.bytes.len() - old_tail;
        let tail = if next > u128::from(u64::MAX) { WIDE_BITMAP_BYTES } else { BITMAP_BYTES.max(old_tail) };
        let growth = width + tail - old_tail;
        if growth > room || payload + width > MAX_CLUSTER_PAYLOAD {
            return None;
        }
        if let Some(ReadCacheBudget(governor, dataset)) = budget {
            governor.admit_for_partition(*dataset, BudgetCategory::DataCache, growth as u64).ok()?;
        }
        let mut bytes = std::mem::take(&mut self.bytes).into_vec();
        if bytes.try_reserve_exact(growth).is_err() {
            self.bytes = bytes.into_boxed_slice();
            if let Some(ReadCacheBudget(governor, dataset)) = budget {
                governor.release_for_partition(*dataset, BudgetCategory::DataCache, growth as u64);
            }
            return None;
        }
        bytes.truncate(payload);
        if at == payload {
            bytes.extend_from_slice(data);
        } else {
            bytes.resize(payload + width, 0);
            bytes.copy_within(at..payload, at + width);
            bytes[at..at + width].copy_from_slice(data);
        }
        bytes.extend_from_slice(&next.to_le_bytes()[..tail]);
        self.bytes = bytes.into_boxed_slice();
        self.layout = layout;
        self.page = base;
        self.back_pages = preferred;
        Some(growth)
    }

    // Keep the preferred starts in file order. Verify both positions and
    // obtain the smaller allocation before changing any resident metadata.
    fn trim_to_pair(&mut self, payload: usize, tables: usize) -> Option<usize> {
        if !self.layout.clustered() || self.chances == 0 {
            return None;
        }
        let mask = self.cluster_mask();
        let width = self.cluster_width(mask);
        let stride = (width / PAGE_BYTES) as u32;
        let prefix = self.prefix_bytes();
        let keep = if prefix == 0 { 2 * width } else { prefix + width };
        let saved = self.bytes.len() - keep;
        if saved < payload.checked_add(tables)? || saved > payload.saturating_mul(2) {
            return None;
        }
        let [hot, warm] = self.back_pages.to_be_bytes();
        let low = hot.min(warm);
        let high = hot.max(warm);
        let both = (1_u128 << low) | (1_u128 << high);
        if low == high || mask & both != both {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(keep).ok()?;
        if prefix == 0 {
            for slot in [low, high] {
                let at = Self::cluster_rank(mask, 1_u128 << slot, width);
                bytes.extend_from_slice(&self.bytes[at..at + width]);
            }
            self.page += u32::from(high) * stride;
            self.back_pages = u16::from(high - low) * stride as u16;
            self.layout = CopyLayout::pair(hot == low);
        } else {
            let at = prefix + Self::cluster_rank(mask, 1_u128 << hot, width);
            bytes.extend_from_slice(&self.bytes[..prefix]);
            bytes.extend_from_slice(&self.bytes[at..at + width]);
            self.page += u32::from(hot) * stride;
            self.back_pages = 0;
            self.layout = CopyLayout::PageAndBody;
        }
        self.bytes = bytes.into_boxed_slice();
        self.chances -= 1;
        Some(saved)
    }

    fn replace_cluster_page(&mut self, page: u32, data: &[u8]) -> Option<u32> {
        let width = data.len();
        let (base, mask, preferred) = self.cluster_parts(page, width)?;
        let stride = (width / PAGE_BYTES) as u32;
        let bit = 1_u128 << ((page - base) / stride);
        let tail = self.bitmap_bytes();
        if tail == BITMAP_BYTES && (mask | bit) > u128::from(u64::MAX) {
            return None;
        }
        if mask & bit != 0 {
            let at = self.prefix_bytes() + Self::cluster_rank(mask, bit, width);
            self.bytes[at..at + width].copy_from_slice(data);
            return Some(page);
        }
        let [hot, warm] = preferred.to_be_bytes();
        let cold = mask & !(1_u128 << hot) & !(1_u128 << warm);
        if cold == 0 {
            return None;
        }
        let outgoing = cold.trailing_zeros();
        let victim = 1_u128 << outgoing;
        let kept = mask ^ victim;
        let at = self.prefix_bytes() + Self::cluster_rank(kept, bit, width);
        let from = self.prefix_bytes() + Self::cluster_rank(mask, victim, width);
        self.move_window(from, at, data);
        let end = self.bytes.len();
        self.bytes[end - tail..].copy_from_slice(&(kept | bit).to_le_bytes()[..tail]);
        self.page = base;
        self.back_pages = preferred;
        Some(base + outgoing * stride)
    }

    fn move_window(&mut self, from: usize, at: usize, data: &[u8]) {
        let len = data.len();
        if at < from {
            self.bytes.copy_within(at..from, at + len);
        } else if at > from {
            self.bytes.copy_within(from + len..at + len, from);
        }
        self.bytes[at..at + len].copy_from_slice(data);
    }

    fn triple_source(&self, offset: u64) -> Option<(u64, &[u8], usize)> {
        let [low, middle, high] = self.triple_pages()?.map(|p| u64::from(p) * WINDOW_UNIT);
        let len = self.bytes.len() / 3;
        if offset >= high {
            return Some((high, &self.bytes[2 * len..], 2));
        }
        let end = if middle + len as u64 == high { 3 * len } else { 2 * len };
        if offset >= middle {
            Some((middle, &self.bytes[len..end], 1))
        } else if low + len as u64 == middle {
            Some((low, &self.bytes[..end], 0))
        } else {
            Some((low, &self.bytes[..len], 0))
        }
    }

    // Return the previous page at the replaced position, or the same
    // page for a concurrent fill that did not displace a range.
    fn replace_third(&mut self, page: u32, data: &[u8]) -> Option<u32> {
        let len = data.len();
        if len == 0 || len.checked_mul(3)? != self.bytes.len() {
            return None;
        }
        let [hot, warm, cold] = self.layout.triple_order()?;
        let pages = self.triple_pages()?;
        if let Some(slot) = pages.iter().position(|&p| p == page) {
            // Another reader already installed this window during the miss.
            self.bytes[slot * len..(slot + 1) * len].copy_from_slice(data);
            return Some(page);
        }
        let low = pages[hot.min(warm)];
        let high = pages[hot.max(warm)];
        let (highest, gaps, at) = Self::triple_plan(low, high, page, len)?;
        self.move_window(cold * len, at, data);
        self.page = highest;
        self.back_pages = gaps;
        self.layout = CopyLayout::triple(at / len, hot < warm);
        Some(pages[cold])
    }

    // At an overlapping outer edge, keep the full preferred window and
    // the incoming range in the same four pages. Never join across a gap.
    fn slide_adjacent_pair(&mut self, page: u32, data: &[u8]) -> bool {
        const WIDTH: usize = 2 * PAGE_BYTES;
        if data.len() != WIDTH || self.bytes.len() != 2 * WIDTH {
            return false;
        }
        let Some(lower) = self.lower_page() else { return false; };
        if lower.checked_add(2) != Some(self.page) {
            return false;
        }
        let (right, high, new_lower) = match self.layout {
            CopyLayout::PairPreferHigher if self.page.checked_add(1) == Some(page) =>
                (true, page, lower + 1),
            CopyLayout::PairPreferLower if page.checked_add(1) == Some(lower) =>
                (false, lower + 1, page),
            _ => return false,
        };
        let (keep_at, fill_at) = if right { (0, WIDTH) } else { (WIDTH, 0) };
        self.bytes.copy_within(PAGE_BYTES..3 * PAGE_BYTES, keep_at);
        self.bytes[fill_at..fill_at + WIDTH].copy_from_slice(data);
        self.page = high;
        self.back_pages = if new_lower == 0 { 0 } else { 2 };
        true
    }

    // Both halves have already been paid for. Preserve the most recently
    // served one and move it only if the new range crosses it.
    fn replace_partner(&mut self, page: u32, data: &[u8]) -> Option<bool> {
        let len = data.len();
        if len.checked_mul(2)? != self.bytes.len() {
            return None;
        }
        let lower = self.lower_page()?;
        if page == lower || page == self.page {
            // Another reader filled this exact range during the miss.
            let start = if page == lower { 0 } else { len };
            self.bytes[start..start + len].copy_from_slice(data);
            return Some(true);
        }
        let keep_lower = self.layout == CopyLayout::PairPreferLower;
        let kept = if keep_lower { lower } else { self.page };
        let back_pages = pair_distance(kept, page, len as u64)?;
        let incoming_lower = page < kept;
        let (low, high) = self.bytes.split_at_mut(len);
        if incoming_lower {
            if keep_lower { high.copy_from_slice(low); }
            low.copy_from_slice(data);
        } else {
            if !keep_lower { low.copy_from_slice(high); }
            high.copy_from_slice(data);
        }
        self.page = page.max(kept);
        self.back_pages = back_pages;
        self.layout = CopyLayout::pair(!incoming_lower);
        Some(true)
    }

    fn touch_forward_pages(&mut self, start: usize, end: usize) -> u64 {
        // Called only for a nonempty hit in this intact, at most eight-page window.
        debug_assert!(start < end && end <= 8 * PAGE_BYTES);
        let covered = (1_u16 << end.div_ceil(PAGE_BYTES)) - (1_u16 << (start / PAGE_BYTES));
        let touched = self.back_pages & covered;
        self.back_pages &= !touched;
        u64::from(touched.count_ones())
    }

    fn record_hit(&mut self) {
        self.chances = (self.chances + 1).min(MAX_CHANCES);
    }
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
            #[cfg(target_os = "linux")]
            hosted: None,
            pending_fills: [None; FILL_TICKET_CAPACITY],
            fixed_reads_pending: 0,
            fixed_page_hit: None,
            fixed_metadata_reply: None,
            data: Entries::default(),
            order: VecDeque::new(),
            bound,
            max_bytes,
            current_bytes: 0,
            shifted_pair: None,
            pressure: None,
            denied: RefusalHistory::default(),
            hot_scan: HotScan::default(),
            recent_fills: 0,
            file_returns: None,
            window_misses: [None; WINDOW_HINTS],
            summaries: [None; WINDOW_SUMMARIES],
            next_candidate: 0,
            budget: None,
            stats: ReadCacheStats::default(),
        }
    }

    /// Select sealed storage only on a native mounted owner with a live
    /// hosted READ carrier. Never promote existing heap rows by copying.
    #[cfg(target_os = "linux")]
    pub(crate) fn enable_hosted(&mut self) -> bool {
        if self.hosted.is_some() { return true; }
        if self.stats.fills != 0 || !self.data.is_empty()
            || self.pending_fills.iter().any(Option::is_some)
        {
            return false;
        }
        self.hosted = Some(Box::new(hosted::Hosted::new()));
        true
    }

    pub(crate) fn mounted() -> Self {
        let mut cache = Self::new(FIRST_READ_SLOTS);
        cache.file_returns = Some(FileReturns::default());
        cache
    }

    // A departure takes its extra slot with it. Ordinary replacement
    // can maintain the current count but cannot increase it above base.
    fn entry_limit(&self) -> usize {
        self.bound.max(self.data.len())
    }

    /// Install the mount's fixed budget and report whether it permits retention.
    pub(crate) fn set_budget(&mut self, governor: Governor, dataset: BudgetPartitionKey) -> bool {
        self.clear();
        let limit = governor.partition_limit(dataset, BudgetCategory::DataCache);
        self.max_bytes = self
            .max_bytes
            .min(usize::try_from(limit).unwrap_or(usize::MAX));
        self.budget = Some(ReadCacheBudget(governor, dataset));
        self.max_bytes != 0 && self.bound != 0
    }

    pub(crate) fn set_pressure(&mut self, pressure: Weak<Mutex<dyn PoolVictims + Send>>) {
        self.pressure = Some(pressure);
    }

    // Called with both cache locks. Don't disturb referenced entries or
    // grow this mount's tables. One cold victim must fund the entire fill.
    pub(crate) fn donate(&mut self, request: FundingRequest) -> bool {
        let FundingRequest { recipient, growth, max_victim } = request;
        let Some(ReadCacheBudget(governor, donor)) = &self.budget else {
            return false;
        };
        if *donor == recipient || self.data.len() < 2 {
            return false;
        }
        // Advance the donor cursor without moving its local clock or
        // consuming chances. Price nearby cold candidates in one governor turn.
        let len = self.order.len();
        let next = &mut self.next_candidate;
        let order = &self.order;
        let data = &self.data;
        let victims = (0..len.min(8)).filter_map(|_| {
            let index = *next % len;
            *next = index + 1;
            let entry = &data[&order[index]];
            let bytes = entry.bytes.len();
            (entry.chances == 0 && (growth..=max_victim).contains(&bytes))
                .then_some((index, bytes as u64))
        });
        let Some(index) = governor.exchange_cold_data(*donor, recipient, growth as u64, victims) else {
            return false;
        };
        let ino = self.order[index];
        let bytes = self.data[&ino].bytes.len();
        self.order.remove(index);
        self.next_candidate = index;
        self.discard(ino).expect("queue tracks resident entries");
        self.stats.sibling_evictions = self.stats.sibling_evictions.saturating_add(1);
        self.stats.evictions = self.stats.evictions.saturating_add(1);
        self.stats.evicted_bytes = self.stats.evicted_bytes.saturating_add(bytes as u64);
        self.release(bytes - growth);
        true
    }

    fn release(&self, bytes: usize) {
        if bytes != 0 {
            if let Some(ReadCacheBudget(governor, dataset)) = &self.budget {
                governor.release_for_partition(*dataset, BudgetCategory::DataCache, bytes as u64);
            }
        }
    }

    // Keep timing and counts under the same lock. Bypasses record neither.
    pub(super) fn record_fixed_read_busy(&mut self) {
        self.stats.fixed_reads_inline_busy = self.stats.fixed_reads_inline_busy.saturating_add(1);
    }

    pub(super) fn record_fixed_read_refusal(&mut self, refusal: FixedReadRefusal) {
        let stats = &mut self.stats;
        stats.fixed_reads_inline_unavailable = stats.fixed_reads_inline_unavailable.saturating_add(1);
        match refusal {
            FixedReadRefusal::Unavailable => (),
            #[cfg(test)]
            FixedReadRefusal::PoolWorkerCredit => stats.fixed_reads_inline_pool_credit = stats.fixed_reads_inline_pool_credit.saturating_add(1),
            #[cfg(test)]
            FixedReadRefusal::HostWorkerCredit => stats.fixed_reads_inline_host_credit = stats.fixed_reads_inline_host_credit.saturating_add(1),
            #[cfg(test)]
            FixedReadRefusal::WorkerUnconfigured => stats.fixed_reads_inline_unconfigured = stats.fixed_reads_inline_unconfigured.saturating_add(1),
        }
    }

    pub(crate) fn record_probe_time(&mut self, hit: bool, elapsed: std::time::Duration) {
        let total = if hit { &mut self.stats.hit_probe_ns } else { &mut self.stats.miss_probe_ns };
        *total = total.saturating_add(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
    }

    pub(crate) fn activity(&self) -> ReadCacheStats {
        self.stats
    }

    pub(crate) fn sample(&self) -> ReadCacheSample {
        // Sample entry metadata only at status time, not on the read path.
        // The mounted table holds at most MAX_MOUNT_SLOTS entries. Never touch payloads.
        let mut residency = ReadCacheResidency {
            table_bytes: self.table_bytes() as u64,
            ..ReadCacheResidency::default()
        };
        for entry in self.data.values() {
            let mut bytes = entry.bytes.len() as u64;
            let windows = match entry.layout {
                CopyLayout::Complete => {
                    residency.whole_files += 1;
                    residency.whole_file_bytes += bytes;
                    0
                }
                CopyLayout::CompleteZero => {
                    residency.whole_files += 1;
                    residency.zero_files += 1;
                    residency.zero_file_logical_bytes += u64::from(entry.page);
                    0
                }
                CopyLayout::Window | CopyLayout::EofTail => {
                    residency.one_window_entries += 1;
                    1
                }
                CopyLayout::PairPreferLower | CopyLayout::PairPreferHigher
                | CopyLayout::PageAndBody | CopyLayout::PageAndEofTail => {
                    residency.two_window_entries += 1;
                    2
                }
                CopyLayout::Cluster | CopyLayout::PageAndCluster => {
                    let bitmap = entry.bitmap_bytes() as u64;
                    bytes -= bitmap;
                    residency.table_bytes += bitmap;
                    let count = u64::from(entry.cluster_mask().count_ones())
                        + u64::from(entry.layout.has_page_prefix());
                    if count == 3 {
                        residency.three_window_entries += 1;
                    } else {
                        residency.cluster_entries += 1;
                        residency.cluster_windows += count;
                    }
                    count
                }
                _ => {
                    residency.three_window_entries += 1;
                    3
                }
            };
            // Exclude the header of larger body windows and bitmap
            // storage from the large-window gauges.
            if windows != 0 {
                residency.windows += windows;
                residency.window_bytes += bytes;
                if entry.layout.has_page_prefix() {
                    residency.large_windows += windows - 1;
                    residency.large_window_bytes += bytes - WINDOW_UNIT;
                } else if bytes > windows * WINDOW_UNIT {
                    residency.large_windows += windows;
                    residency.large_window_bytes += bytes;
                }
            }
            match entry.chances {
                0 => residency.zero_chance_bytes += bytes,
                1 => residency.one_chance_bytes += bytes,
                _ => residency.two_chance_bytes += bytes,
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(hosted) = &self.hosted { hosted.residency(&mut residency); }
        let mut history = ReadCacheHistory {
            pending_fills: self.pending_fills.iter().flatten().count() as u64,
            fixed_reads_pending: u64::from(self.fixed_reads_pending),
            detailed_files: self.window_misses.iter().flatten().count() as u64,
            summary_capacity: self.summaries.len() as u64,
            refusal_capacity: self.denied.0.len() as u64,
            ..ReadCacheHistory::default()
        };
        for group in self.denied.0.iter().flatten() {
            history.refusal_groups += 1;
            if matches!(group.range, RefusedRange::Windows { .. } | RefusedRange::Offsets { .. }) {
                history.refused_windows += group.members();
            } else {
                history.refused_files += group.members();
            }
        }
        for summary in self.summaries.iter().flatten() {
            history.summary_slots += 1;
            history.summary_files += match summary.files {
                SummaryFiles::Nearby { members, .. } => u64::from(members.count_ones()),
                SummaryFiles::Offsets(pages) => pages.iter().filter(|&&page| page != 0).count() as u64,
                SummaryFiles::One { .. } => 1,
            };
        }
        ReadCacheSample {
            dataset: self.budget.as_ref().map(|budget| budget.1),
            activity: self.stats,
            residency,
            history,
        }
    }

    pub(crate) fn table_bytes(&self) -> usize {
        self.data.allocation_size() + self.order.capacity() * size_of::<u64>()
    }

    fn prepare_tables(&self, ino: u64) -> Option<TableRefill> {
        self.prepare_with_limit(ino, self.entry_limit())
    }

    fn prepare_with_limit(&self, ino: u64, limit: usize) -> Option<TableRefill> {
        let len = self.data.len();
        let grows = len < limit && !self.data.contains_key(&ino);
        let final_len = len + usize::from(grows);
        let reserve = if grows { (len * 2).min(limit).max(final_len) } else { len };
        let mut data = None;
        let mut order = None;
        if self.data.capacity() == len {
            // Removing a victim might leave a tombstone, not an insertable
            // slot. Rebuild privately if no spare bucket is guaranteed.
            let mut next = Entries::with_hasher(self.data.hasher().clone());
            next.try_reserve(reserve).ok()?;
            data = Some(next);
        }
        if self.order.capacity() < final_len {
            let mut next = VecDeque::new();
            next.try_reserve_exact(reserve).ok()?;
            order = Some(next);
        }
        let bytes = data.as_ref().unwrap_or(&self.data).allocation_size()
            + order.as_ref().unwrap_or(&self.order).capacity() * size_of::<u64>();
        Some(TableRefill { data, order, bytes })
    }

    /// Convenience constructor: entry-count bound with the default byte limit.
    pub fn new(bound: usize) -> Self {
        Self::with_byte_limit(bound, DEFAULT_READ_CACHE_MAX_BYTES)
    }

    /// Total bytes currently stored in the cache.
    #[allow(dead_code)]
    pub fn used_bytes(&self) -> usize {
        #[cfg(target_os = "linux")]
        if let Some(hosted) = &self.hosted { return hosted.charged(); }
        self.current_bytes
    }

    /// Whether an entry of `len` bytes can be admitted without bypass.
    pub fn can_admit_len(&self, len: usize) -> bool {
        self.max_bytes != 0 && len <= self.max_bytes
    }

    /// Look up cached data for `ino`. Returns `None` on miss.
    /// On hit, gives the entry a second chance at eviction.
    #[allow(dead_code)]
    pub fn get(&mut self, ino: u64) -> Option<&[u8]> {
        let entry = self.data.get_mut(&ino)?;
        if !entry.whole_bytes()?.is_empty() {
            entry.record_hit();
        }
        entry.whole_bytes()
    }

    /// Look up a byte range from the cache. Returns the sub-slice on full
    /// coverage hit; returns `None` on partial coverage or miss.
    ///
    /// This enables page-cache fill-on-miss semantics: the cache stores the
    /// file contents known at the last fill, and `get_range` serves only
    /// when the requested range is fully contained in the cached data.
    pub fn get_range(
        &mut self,
        ino: u64,
        offset: u64,
        size: u32,
        minimum_generation: u64,
    ) -> Option<Vec<u8>> {
        self.get_with_end(ino, offset, size, minimum_generation, false, <[u8]>::to_vec)
    }

    /// Read up to a known EOF. The caller must fence the entire inode, not
    /// just the requested range: a distant sparse write can advance EOF.
    #[cfg(test)]
    pub(crate) fn get_through_eof(
        &mut self,
        ino: u64,
        offset: u64,
        size: u32,
        minimum_generation: u64,
    ) -> Option<Vec<u8>> {
        self.get_with_end(ino, offset, size, minimum_generation, true, <[u8]>::to_vec)
    }

    /// Copy the validated range into the caller's reply storage while the
    /// entry is stable. A miss never touches that storage. `through_eof`
    /// requires the caller to fence the entire inode, including sparse growth.
    pub(crate) fn get_with_end<T>(
        &mut self,
        ino: u64,
        offset: u64,
        size: u32,
        minimum_generation: u64,
        through_eof: bool,
        copy_hit: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        let reply = self.data.get_mut(&ino).and_then(|entry| {
            if entry.generation < minimum_generation {
                return None;
            }
            if !entry.layout.whole() && !through_eof {
                return None;
            }
            let base = u64::from(entry.page) * WINDOW_UNIT;
            // Both halves share a generation. Join them for coverage only
            // when the lower range ends at the higher file offset.
            let lower_half = offset < base;
            let tail_pair = entry.layout == CopyLayout::PageAndEofTail;
            let (base, source, slot, eof) = if let Some(whole) = entry.whole_bytes() {
                (0, whole, 0, true)
            } else if entry.layout.paired() || entry.layout == CopyLayout::PageAndBody || tail_pair {
                let split = if entry.layout.paired() { entry.bytes.len() / 2 } else { PAGE_BYTES };
                let (lower, higher) = entry.bytes.split_at(split);
                if lower_half {
                    let start = u64::from(entry.lower_page()?) * WINDOW_UNIT;
                    let contiguous = start.checked_add(lower.len() as u64) == Some(base);
                    (start, if contiguous { entry.bytes.as_ref() } else { lower }, 0, tail_pair && contiguous)
                } else {
                    (base, higher, 1, tail_pair)
                }
            } else if matches!(entry.layout, CopyLayout::Window | CopyLayout::EofTail) {
                (base, entry.bytes.as_ref(), 0, entry.layout != CopyLayout::Window)
            } else {
                let (base, source, slot) = if entry.layout.clustered() {
                    entry.cluster_source(offset)?
                } else {
                    entry.triple_source(offset)?
                };
                (base, source, slot, false)
            };
            let start = usize::try_from(offset.checked_sub(base)?).ok()?;
            let end = start.checked_add(size as usize)?;
            let end = if through_eof && eof {
                end.min(source.len())
            } else {
                end
            };
            let bytes = source.get(start..end)?;
            let served = bytes.len() as u64;
            let reply = copy_hit(bytes);
            if served != 0 {
                if entry.layout.paired() {
                    if self.shifted_pair == Some(ino) {
                        self.shifted_pair = None;
                    }
                    entry.layout = CopyLayout::pair(lower_half);
                } else if entry.layout.clustered() {
                    let [hot, _] = entry.back_pages.to_be_bytes();
                    if slot < u128::BITS as usize && slot != usize::from(hot) {
                        entry.back_pages = u16::from_be_bytes([slot as u8, hot]);
                    }
                } else if entry.layout == CopyLayout::Window {
                    if entry.back_pages != 0 {
                        self.stats.forward_extra_pages_first_hit = self.stats.forward_extra_pages_first_hit
                            .saturating_add(entry.touch_forward_pages(start, end));
                    }
                } else if !matches!(entry.layout,
                    CopyLayout::Complete | CopyLayout::CompleteZero | CopyLayout::EofTail
                        | CopyLayout::PageAndBody | CopyLayout::PageAndEofTail)
                {
                    entry.layout = entry.layout.promote(slot);
                }
                entry.record_hit();
            }
            self.stats.hits = self.stats.hits.saturating_add(1);
            self.stats.hit_bytes = self.stats.hit_bytes.saturating_add(served);
            if !entry.layout.whole() {
                self.stats.window_hits = self.stats.window_hits.saturating_add(1);
                self.stats.window_hit_bytes = self.stats.window_hit_bytes.saturating_add(served);
            }
            Some(reply)
        });
        if reply.is_none() {
            self.stats.misses = self.stats.misses.saturating_add(1);
            self.stats.miss_requested_bytes = self.stats.miss_requested_bytes.saturating_add(u64::from(size));
        }
        reply
    }

    /// Insert `data` for `ino` into the cache.  Enforces both entry-count
    /// and byte-size limits.
    ///
    /// If the data is larger than `max_bytes`, it is not cached — caching it
    /// would force all other entries out, rendering the cache useless for
    /// normal-sized files.
    ///
    /// Otherwise, entries are evicted until both the entry-count bound
    /// and `max_bytes` are satisfied.
    pub fn insert(&mut self, ino: u64, data: impl AsRef<[u8]>, generation: u64) {
        self.fill(ino, None, data.as_ref(), generation);
    }

    fn window_hint(&self, ino: u64) -> Option<usize> {
        self.window_misses.iter().position(|row| row.is_some_and(|miss| miss.ino == ino))
    }

    fn take_summary(&mut self, ino: u64) -> Option<WindowMiss> {
        self.summaries.iter_mut().find_map(|slot| WindowSummary::take(slot, ino))
    }

    fn save_summary(&mut self, old: WindowMiss) {
        let free = self.summaries.iter().position(Option::is_none);
        // Give common offsets room to form the denser bitmap first.
        let pack = free.unwrap_or(WINDOW_SUMMARIES) >= WINDOW_SUMMARIES / 2;
        if old.previous_body == 0 && self.summaries.iter_mut().flatten().any(|s| s.include(&old, pack)) {
            return;
        }
        let slot = free.unwrap_or_else(|| {
            let count = &mut self.stats.window_summary_replacements;
            *count = count.saturating_add(1);
            old.ino as usize % WINDOW_SUMMARIES
        });
        self.summaries[slot] = Some(WindowSummary::save(old));
    }

    fn forget_window_hint(&mut self, ino: u64) {
        if let Some(index) = self.window_hint(ino) {
            self.window_misses.copy_within(index + 1.., index);
            self.window_misses[WINDOW_HINTS - 1] = None;
        } else {
            self.take_summary(ino);
        }
    }

    /// Check demand while the probe lock is held. A scan changes only these hints.
    pub(crate) fn repeated_window(
        &mut self,
        ino: u64,
        offset: u64,
        size: u32,
        generation: u64,
    ) -> Option<u32> {
        let page = u32::try_from(offset / WINDOW_UNIT).ok()?;
        if u64::from(page) * WINDOW_UNIT != offset {
            return None;
        }
        let size = NonZeroU32::new(size)?;
        let (index, prior, restored) = if let Some(index) = self.window_hint(ino) {
            (index, self.window_misses[index], false)
        } else {
            // Read first: returning and departing inodes can share a slot.
            let prior = self.take_summary(ino);
            if let Some(old) = self.window_misses[WINDOW_HINTS - 1] {
                self.save_summary(old);
            }
            (WINDOW_HINTS - 1, prior, prior.is_some())
        };
        let prior = prior.filter(|m| m.generation == generation);
        // A one-page header has a fixed length, independent of the body.
        // A different body width still starts with no interior history.
        let first_page = page == 0 && size.get() as usize == PAGE_BYTES;
        let keep_header = page != 0 && packed_stride(size.get() as usize).is_some()
            && prior.is_some_and(|m| m.header == HeaderMiss::Page);
        let mut miss = prior
            .filter(|m| m.size == size || (first_page && packed_stride(m.size.get() as usize).is_some()))
            .unwrap_or(WindowMiss {
                ino, generation, size, body: 0, previous_body: 0,
                header: if keep_header { HeaderMiss::Page } else { HeaderMiss::None },
                older_delta: 0, cycle: false, seen_base: 0, seen: [0; WIDE_BITMAP_BYTES],
                displaced: [0; DISPLACED_PAGES], displaced_len: 0,
            });
        miss.cycle = false;
        let history = miss.size == size && miss.displaced_index(page).is_some();
        if history {
            self.stats.window_history_misses = self.stats.window_history_misses.saturating_add(1);
        }
        let repeat = if page == 0 {
            let kind = if first_page { HeaderMiss::Page } else { HeaderMiss::SameWidth };
            std::mem::replace(&mut miss.header, kind) == kind || history
        } else if page == miss.body {
            true
        } else {
            let cold = miss.cold_repeat(page);
            miss.cycle = (cold && page != miss.previous_body)
                || (miss.older_delta != 0
                    && miss.previous_body.checked_add_signed(i32::from(miss.older_delta)) == Some(page));
            let repeat = page == miss.previous_body || miss.cycle || history;
            if pair_distance(page, miss.body, u64::from(size.get())).is_some() {
                miss.older_delta = if miss.previous_body == 0 || page == miss.previous_body {
                    0
                } else {
                    i16::try_from(i64::from(miss.previous_body) - i64::from(miss.body)).unwrap_or(0)
                };
                miss.previous_body = miss.body;
            } else {
                miss.older_delta = 0;
                miss.previous_body = 0;
            }
            miss.body = page;
            repeat
        };
        self.window_misses.copy_within(..index, 1);
        self.window_misses[0] = Some(miss);
        if restored && repeat {
            self.stats.window_summary_repeats = self.stats.window_summary_repeats.saturating_add(1);
        }
        repeat.then_some(page)
    }

    pub(crate) fn fill(
        &mut self,
        ino: u64,
        window: Option<u32>,
        data: &[u8],
        generation: u64,
    ) {
        let shape = window.map_or(FillShape::Complete, FillShape::Window);
        self.fill_shape(ino, shape, data, generation);
    }

    fn fill_shape(&mut self, ino: u64, shape: FillShape, data: &[u8], generation: u64) {
        self.admit(ino, shape, data, generation, #[cfg(target_os = "linux")] None);
    }

    fn admit(&mut self, ino: u64, shape: FillShape, data: &[u8], generation: u64,
        #[cfg(target_os = "linux")] result: Option<&tidefs_local_filesystem::HostedReadData>,
    ) {
        #[cfg(target_os = "linux")]
        if let Some(hosted) = &mut self.hosted {
            let inserted = match shape {
                FillShape::Complete | FillShape::Window(_) => hosted.retain(
                    ino, shape.page(), data, result, generation, self.bound, self.max_bytes, self.budget.as_ref(),
                ).is_some(),
                // Do not assume a short partial window proves EOF.
                FillShape::EofTail(_) => false,
                #[cfg(test)]
                FillShape::Forward(_) => false,
            };
            if inserted {
                self.record_fill(ino, shape, data.len(), FillFunding::Local);
            } else {
                self.stats.refused_fills = self.stats.refused_fills.saturating_add(1);
                if shape.page().is_some() {
                    self.stats.window_refused_fills = self.stats.window_refused_fills.saturating_add(1);
                }
            }
            return;
        }
        let window = shape.page();
        if let Some(funding) = self.try_insert(ino, shape, data, generation, Self::prepare_payload) {
            self.record_fill(ino, shape, data.len(), funding);
        } else {
            self.stats.refused_fills = self.stats.refused_fills.saturating_add(1);
            if window.is_some() {
                self.stats.window_refused_fills = self.stats.window_refused_fills.saturating_add(1);
            }
        }
    }

    fn record_fill(&mut self, ino: u64, shape: FillShape, len: usize, funding: FillFunding) {
        self.denied.after_fill(ino, funding);
        self.stats.fills = self.stats.fills.saturating_add(1);
        self.stats.fill_bytes = self.stats.fill_bytes.saturating_add(len as u64);
        if shape.page().is_some() {
            self.stats.window_fills = self.stats.window_fills.saturating_add(1);
            self.stats.window_fill_bytes = self.stats.window_fill_bytes.saturating_add(len as u64);
        }
    }

    #[cfg(test)]
    fn try_insert_forward(
        &mut self, ino: u64, page: u32, data: &[u8],
        prepare: impl FnOnce(&[u8]) -> Option<Box<[u8]>>,
    ) -> Option<usize> {
        if self.data.contains_key(&ino) || self.data.len() >= self.entry_limit() {
            return None;
        }
        let ReadCacheBudget(governor, dataset) = self.budget.as_ref()?;
        let tables = self.prepare_tables(ino)?;
        // A table rebuilt after deletions can shrink. The ordinary fill
        // reconciles that credit; a forward fill only spends spare bytes.
        let overhead = tables.bytes.checked_sub(self.table_bytes())? as u64;
        let vacant = self.bound - self.data.len() - 1;
        let table_allowance = if tables.data.as_ref().unwrap_or(&self.data).capacity() < self.bound
            || tables.order.as_ref().unwrap_or(&self.order).capacity() < self.bound
        {
            // Budget for the next table rebuilds without allocating them.
            self.bound * 2 * size_of::<ReadCacheEntry>()
        } else {
            0
        };
        let headroom = vacant * PAGE_BYTES + table_allowance;
        let local_room = self.max_bytes.checked_sub(self.current_bytes + tables.bytes + headroom)?;
        let maximum = data.len().min(local_room) / PAGE_BYTES;
        let ticket = governor.admit_partition_prefix(
            *dataset, BudgetCategory::DataCache, overhead, WINDOW_UNIT, 2..=maximum as u64, headroom as u64,
        )?;
        let len = (ticket.size - overhead) as usize;
        let Some(payload) = prepare(&data[..len]) else {
            // Return both the prefix and its table growth before the
            // demanded page runs through ordinary admission.
            governor.release_for_partition(*dataset, BudgetCategory::DataCache, ticket.size);
            return None;
        };
        self.recent_fills = 0;
        self.install_copy(ino, FillShape::Forward(page), payload, LIVE_HISTORY_TAG, Some(tables));
        Some(len)
    }

    // Fund the missing range without evicting either this entry or a sibling.
    // The pair is one entry in file order, with the original EOF witness.
    fn try_pair_eof_tail(&mut self, ino: u64, shape: FillShape, data: &[u8], generation: u64) -> Option<bool> {
        let current = self.current_bytes;
        let cap = self.max_bytes;
        let tables = if self.budget.is_some() { self.table_bytes() } else { 0 };
        let entry = self.data.get_mut(&ino)?;
        if entry.generation != generation {
            return matches!(shape, FillShape::EofTail(_)).then_some(false);
        }
        let (page, tail, page_first) = match (shape, entry.layout) {
            (FillShape::EofTail(tail), CopyLayout::Window)
                if entry.bytes.len() == PAGE_BYTES && entry.page < tail => (entry.page, tail, false),
            (FillShape::Window(page), CopyLayout::EofTail)
                if data.len() == PAGE_BYTES && page < entry.page => (page, entry.page, true),
            (FillShape::EofTail(_), _) => return Some(false),
            _ => return None,
        };
        let Some(distance) = pair_distance(page, tail, WINDOW_UNIT) else { return Some(false); };
        if data.len() > cap.saturating_sub(current + tables) {
            return Some(false);
        }
        if let Some(ReadCacheBudget(governor, dataset)) = &self.budget {
            if governor.admit_for_partition(*dataset, BudgetCategory::DataCache, data.len() as u64).is_err() {
                return Some(false);
            }
        }
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(entry.bytes.len() + data.len()).is_err() {
            self.release(data.len());
            return Some(false);
        }
        let (lower, higher) = if page_first { (data, entry.bytes.as_ref()) } else { (entry.bytes.as_ref(), data) };
        bytes.extend_from_slice(lower);
        bytes.extend_from_slice(higher);
        entry.bytes = bytes.into_boxed_slice();
        entry.page = tail;
        entry.back_pages = distance;
        entry.layout = CopyLayout::PageAndEofTail;
        self.current_bytes += data.len();
        Some(true)
    }

    // Adding the other half costs one window, no queue or table growth.
    // None means use ordinary replacement. On refusal keep the first half.
    fn try_extend_windows(&mut self, ino: u64, page: u32, data: &[u8], generation: u64) -> Result<Option<FillFunding>, ()> {
        if self.shifted_pair == Some(ino) {
            self.shifted_pair = None;
        }
        let tables = if self.budget.is_some() { self.table_bytes() } else { 0 };
        let Some(entry) = self.data.get_mut(&ino) else { return Ok(None); };
        let len = data.len();
        if entry.generation != generation || entry.layout.whole() {
            return Ok(None);
        }
        if entry.layout == CopyLayout::PageAndEofTail {
            if len != PAGE_BYTES || page.checked_add(1) != Some(entry.page) {
                return Ok(None);
            }
            // Replace the paid full page with the one that joins the tail.
            // Keep the tail bytes, their same-generation EOF, and the charge.
            entry.bytes[..PAGE_BYTES].copy_from_slice(data);
            entry.back_pages = if page == 0 { 0 } else { 1 };
            return Ok(Some(FillFunding::Local));
        }
        if entry.layout == CopyLayout::EofTail {
            return local_extension(self.try_pair_eof_tail(ino, FillShape::Window(page), data, generation));
        }
        let room = self.max_bytes.saturating_sub(self.current_bytes + tables);
        if entry.layout == CopyLayout::PageAndBody {
            // A concurrent fill can return a window already present. A
            // different large body can reuse the paid space at that width.
            if page == 0 && len == PAGE_BYTES {
                entry.bytes[..PAGE_BYTES].copy_from_slice(data);
            } else if page != 0 && len == entry.bytes.len() - PAGE_BYTES {
                if let Some(growth) = entry.grow_cluster(page, data, room, self.budget.as_ref()) {
                    self.current_bytes += growth;
                    return Ok(Some(FillFunding::Local));
                }
                entry.bytes[PAGE_BYTES..].copy_from_slice(data);
                if page != entry.page {
                    self.stats.window_displacements = self.stats.window_displacements.saturating_add(1);
                    entry.page = page;
                }
            } else {
                return Ok(None);
            }
            return Ok(Some(FillFunding::Local));
        }
        if page == 0 && len == PAGE_BYTES && entry.layout != CopyLayout::Window {
            if entry.layout == CopyLayout::PageAndCluster {
                entry.bytes[..PAGE_BYTES].copy_from_slice(data);
                return Ok(Some(FillFunding::Local));
            }
            // Don't replace a whole group of larger body windows for a header.
            let large = match entry.layout {
                CopyLayout::Cluster => entry.cluster_width(entry.cluster_mask()) > PAGE_BYTES,
                layout if layout.paired() => entry.bytes.len() > 2 * PAGE_BYTES,
                _ => entry.bytes.len() > 3 * PAGE_BYTES,
            };
            if large {
                if let Some(growth) = entry.grow_cluster(page, data, room, self.budget.as_ref()) {
                    self.current_bytes += growth;
                    return Ok(Some(FillFunding::Local));
                }
                return Err(());
            }
        }
        let paired = entry.layout.paired();
        let (highest, back_pages, at, layout) = if entry.layout == CopyLayout::Window && entry.bytes.len() != len {
            let (header, body, at) = if page == 0 && entry.page != 0 {
                (len, entry.bytes.len(), 0)
            } else if entry.page == 0 && page != 0 {
                (entry.bytes.len(), len, entry.bytes.len())
            } else {
                return Ok(None);
            };
            if header != PAGE_BYTES || packed_stride(body).is_none() {
                return Ok(None);
            }
            (page.max(entry.page), 0, at, CopyLayout::PageAndBody)
        } else if paired {
            if entry.slide_adjacent_pair(page, data) {
                self.shifted_pair = Some(ino);
                return Ok(Some(FillFunding::Local));
            }
            let cycle = self.window_misses.iter().flatten().any(|hint| {
                hint.cycle && hint.ino == ino && hint.generation == generation
                    && hint.body == page && hint.size.get() as usize == len
            });
            // The header has its own repeat bit. It never advances the
            // interior cycle, even when the reader repeats all three pages.
            let with_header = packed_stride(len).is_some() && (page == 0 || entry.lower_page() == Some(0));
            if !cycle && !with_header {
                return local_extension(entry.replace_partner(page, data));
            }
            if len == 0 || entry.bytes.len() != len.checked_mul(2).ok_or(())? {
                return Ok(None);
            }
            let Some(low) = entry.lower_page() else { return Ok(None); };
            let Some((high, gaps, at)) = ReadCacheEntry::triple_plan(low, entry.page, page, len) else {
                return local_extension(entry.replace_partner(page, data));
            };
            let layout = CopyLayout::triple(at / len, entry.layout == CopyLayout::PairPreferLower);
            (high, gaps, at, layout)
        } else {
            if entry.layout != CopyLayout::Window {
                // A miss on another inode can move this hint during I/O.
                let mut hint = self.window_misses.iter_mut().flatten().find(|hint| {
                    hint.ino == ino && hint.generation == generation && hint.size.get() as usize == len
                });
                if let Some(row) = hint.as_mut() {
                    let returning = row.displaced_index(page);
                    let cold_cycle = row.cycle && row.body == page && u128::from_le_bytes(row.seen) != 0;
                    if returning.is_some() || cold_cycle || (page == 0 && row.header != HeaderMiss::None)
                        || entry.layout == CopyLayout::PageAndCluster
                    {
                        if let Some(growth) = entry.grow_cluster(page, data, room, self.budget.as_ref()) {
                            self.current_bytes += growth;
                            if let Some(index) = returning {
                                row.displaced.copy_within(index + 1.., index);
                                row.displaced[DISPLACED_PAGES - 1] = 0;
                                row.displaced_len -= 1;
                            }
                            return Ok(Some(FillFunding::Local));
                        }
                    }
                }
                let outgoing = if entry.layout.clustered() {
                    // A refused bitmap expansion must not fall through to
                    // replacing the entire paid cluster with a single page.
                    match entry.replace_cluster_page(page, data) {
                        Some(outgoing) => outgoing,
                        None if entry.cluster_parts(page, len).is_some() => return Err(()),
                        None => return Ok(None),
                    }
                } else {
                    let Some(outgoing) = entry.replace_third(page, data) else { return Ok(None); };
                    outgoing
                };
                if outgoing != page {
                    self.stats.window_displacements = self.stats.window_displacements.saturating_add(1);
                    if let Some(hint) = hint {
                        hint.remember_displacement(page, outgoing);
                    }
                }
                return Ok(Some(FillFunding::Local));
            }
            let Some(distance) = pair_distance(page, entry.page, len as u64) else { return Ok(None); };
            let lower = page < entry.page;
            (page.max(entry.page), distance, if lower { 0 } else { len }, CopyLayout::pair(lower))
        };
        let total = entry.bytes.len().checked_add(len).ok_or(())?;
        let fallback = |entry: &mut ReadCacheEntry| {
            if paired { local_extension(entry.replace_partner(page, data)) } else { Err(()) }
        };
        if room < len {
            let result = fallback(entry);
            if result.is_err() {
                self.stats.window_local_room_refusals = self.stats.window_local_room_refusals.saturating_add(1);
            }
            return result;
        }
        let mut bytes = Vec::new();
        let mut funded = FillFunding::Local;
        if let Some(ReadCacheBudget(governor, dataset)) = &self.budget {
            if governor.admit_for_partition(*dataset, BudgetCategory::DataCache, len as u64).is_err() {
                if entry.layout != CopyLayout::Window || entry.bytes.len() != PAGE_BYTES || len != PAGE_BYTES {
                    return fallback(entry);
                }
                // Only a second full page uses sibling credit. Prepare the
                // replacement buffer before asking a donor to drop its copy.
                let recipient = *dataset;
                let key = RefusedFill { ino, generation, window: Some(page), bytes: len };
                funded = self.try_sibling_growth(recipient, key, len, || bytes.try_reserve_exact(total).is_ok())
                    .ok_or(())?;
            }
        }
        let entry = self.data.get_mut(&ino).expect("cache guard preserves the priced window");
        if matches!(funded, FillFunding::Local) && bytes.try_reserve_exact(total).is_err() {
            let result = fallback(entry);
            self.release(len);
            return result;
        }
        bytes.extend_from_slice(&entry.bytes[..at]);
        bytes.extend_from_slice(data);
        bytes.extend_from_slice(&entry.bytes[at..]);
        entry.bytes = bytes.into_boxed_slice();
        entry.layout = layout;
        entry.page = highest;
        entry.back_pages = back_pages;
        self.current_bytes += len;
        Ok(Some(funded))
    }

    // Two turns through the cold slots can spend both chances on a
    // longer hot run. Skip the excess, leaving room for both turns.
    fn scan_mode(&self, byte_width: Option<usize>) -> ScanMode {
        let hot = self.order.iter().take_while(|id| self.data[*id].chances == MAX_CHANCES).count();
        if hot != 0 && hot == self.order.len() {
            return ScanMode::Full;
        }
        if hot == 0 {
            return ScanMode::Mixed(0);
        }
        let cold = self.order.iter().skip(hot).take(hot)
            .take_while(|id| self.data[*id].chances == 0).count();
        let remaining = if cold == 0 { 0 } else { hot - cold };
        if self.order.len() >= self.bound {
            return ScanMode::Mixed(remaining);
        }
        let Some(incoming) = byte_width else { return ScanMode::Mixed(0); };
        let width = self.data[&self.order[0]].bytes.len();
        let is_complete_width = |entry: &ReadCacheEntry| {
            entry.layout == CopyLayout::Complete && entry.bytes.len() == width
        };
        if incoming > width {
            return ScanMode::Mixed(0);
        }
        if width.checked_mul(self.data.len()) == Some(self.current_bytes) {
            // Preserve the single-victim rule for equal complete copies.
            if incoming == width && remaining != 0 && self.data.values().all(is_complete_width) {
                return ScanMode::MixedBytes { remaining, width };
            }
            return ScanMode::Mixed(0);
        }
        // Price the allowance in bytes if even the largest cold copy is
        // smaller than the incoming file. Read the resident widths once.
        let Some(head_bytes) = hot.checked_mul(width) else { return ScanMode::Mixed(0); };
        if head_bytes >= self.current_bytes || head_bytes <= self.current_bytes - head_bytes {
            return ScanMode::Mixed(0);
        }
        let mut entries = self.order.iter().map(|id| &self.data[id]);
        if !entries.by_ref().take(hot).all(is_complete_width) {
            return ScanMode::Mixed(0);
        }
        let Some(tail_max) = entries.try_fold(0_usize, |max, entry| {
            (entry.chances == 0 && entry.layout == CopyLayout::Complete && entry.bytes.len() < incoming)
                .then(|| max.max(entry.bytes.len()))
        }) else { return ScanMode::Mixed(0); };
        ScanMode::SmallerTail { bytes_left: self.current_bytes, width, tail_max }
    }

    fn bypass_cold_file(&mut self, ino: u64, generation: u64, len: usize, byte_pressure: bool) -> bool {
        if self.budget.is_none() || self.data.contains_key(&ino) {
            return false;
        }
        // Fix the mode when protection begins. Hits cannot renew a
        // mixed allowance. If nothing was skipped, reconsider next time.
        if self.hot_scan.mode == ScanMode::Idle {
            let mode = self.scan_mode(byte_pressure.then_some(len));
            if mode == ScanMode::Mixed(0) {
                return false;
            }
            self.hot_scan.mode = mode;
        }
        // Both byte allowances require stable tables and local byte
        // pressure. Bypass checks the active smaller-tail width range.
        match self.hot_scan.mode {
            ScanMode::MixedBytes { width, .. } if !byte_pressure || len != width => return false,
            ScanMode::SmallerTail { .. } if !byte_pressure => return false,
            _ => {}
        }
        self.hot_scan.bypass(ino, generation, len)
    }

    // Consume a returning inode even if the queue cannot grow yet. A
    // return that fails this gate makes no attempt to pay for a slot.
    fn can_expand_for(&mut self, ino: u64) -> bool {
        self.file_returns.as_mut().is_some_and(|history| {
            history.take(ino) && history.displaced == FIRST_READ_SLOTS
        }) && self.budget.is_some()
            && (FIRST_READ_SLOTS..MAX_MOUNT_SLOTS).contains(&self.data.len())
            && !self.data.contains_key(&ino)
            && self.order.front().is_some_and(|id| self.data[id].chances == 0)
    }

    // Pay for one extra slot only from spare credit. On failure the
    // caller still has the original queue and can price a normal refill.
    fn fund_return(&self, ino: u64, bytes: usize) -> Option<TableRefill> {
        let ReadCacheBudget(governor, dataset) = self.budget.as_ref()?;
        let tables = self.prepare_with_limit(ino, MAX_MOUNT_SLOTS)?;
        let growth = tables.bytes.checked_sub(self.table_bytes())?.checked_add(bytes)?;
        if self.current_bytes + self.table_bytes() + growth > self.max_bytes {
            return None;
        }
        governor.admit_for_partition(*dataset, BudgetCategory::DataCache, growth as u64).ok()?;
        Some(tables)
    }

    fn try_sibling_growth(
        &mut self,
        recipient: BudgetPartitionKey,
        key: RefusedFill,
        growth: usize,
        prepare: impl FnOnce() -> bool,
    ) -> Option<FillFunding> {
        // A header at page zero is not a whole file. Different ranges
        // cannot combine their refusals to evict a sibling.
        if !self.denied.record(key, &mut self.stats.refusal_history_losses) {
            self.stats.pressure_deferrals = self.stats.pressure_deferrals.saturating_add(1);
            return None;
        }
        let request = FundingRequest {
            recipient,
            growth,
            max_victim: if key.window.is_some() { growth.saturating_mul(2) } else { usize::MAX },
        };
        // Detach may be joining this callback. Never wait here.
        let funded = self.pressure.as_ref().and_then(Weak::upgrade).is_some_and(|pool| {
            prepare() && pool.try_lock().is_ok_and(|mut mounts| mounts.try_fund(request))
        });
        if !funded {
            self.stats.pressure_retry_failures = self.stats.pressure_retry_failures.saturating_add(1);
            return None;
        }
        self.stats.sibling_grants = self.stats.sibling_grants.saturating_add(1);
        self.stats.sibling_grant_bytes = self.stats.sibling_grant_bytes.saturating_add(growth as u64);
        Some(FillFunding::Sibling)
    }

    fn prepare_payload(data: &[u8]) -> Option<Box<[u8]>> {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(data.len()).ok()?;
        bytes.extend_from_slice(data);
        Some(bytes.into_boxed_slice())
    }

    // Try only the last unreferenced shift, and only when its outer
    // pages alone pay the deficit, including any table growth.
    fn admit_by_trimming_shift(
        &mut self, ino: u64, data: &[u8], generation: u64, remaining: usize,
        old_tables: usize, tables: &mut Option<TableRefill>,
    ) -> Option<FillFunding> {
        let pages = self.current_bytes.checked_sub(remaining)?.div_ceil(PAGE_BYTES);
        if !(1..=2).contains(&pages) {
            return None;
        }
        let id = self.shifted_pair?;
        let entry = self.data.get(&id)?;
        let left = match entry.layout {
            CopyLayout::PairPreferHigher => 1,
            CopyLayout::PairPreferLower => pages - 1,
            _ => return None,
        };
        let saved = pages * PAGE_BYTES;
        let keep = (4 - pages) * PAGE_BYTES;
        let page = entry.lower_page()?.checked_add(left as u32)?;
        let offset = left * PAGE_BYTES;
        let before = self.current_bytes + old_tables;
        let after = self.current_bytes - saved + data.len() + tables.as_ref()?.bytes;
        let ReadCacheBudget(governor, dataset) = self.budget.as_ref()?;
        let trimmed = Self::prepare_payload(entry.bytes.get(offset..offset + keep)?)?;
        let payload = Self::prepare_payload(data)?;
        if after > before {
            governor.admit_for_partition(*dataset, BudgetCategory::DataCache, (after - before) as u64).ok()?;
        }

        let entry = self.data.get_mut(&id).expect("shifted pair is still resident");
        entry.bytes = trimmed;
        entry.layout = CopyLayout::Window;
        entry.page = page;
        entry.back_pages = 0;
        self.shifted_pair = None;
        self.current_bytes -= saved;
        self.forget_window_hint(id);
        self.hot_scan.reset();
        self.recent_fills = 0;
        self.stats.window_trims = self.stats.window_trims.saturating_add(1);
        self.stats.window_trim_bytes = self.stats.window_trim_bytes.saturating_add(saved as u64);
        self.install_copy(ino, FillShape::Complete, payload, generation, tables.take());
        self.release(before.saturating_sub(after));
        Some(FillFunding::Local)
    }

    fn try_insert(
        &mut self,
        ino: u64,
        shape: FillShape,
        data: &[u8],
        generation: u64,
        prepare_sibling_payload: impl FnOnce(&[u8]) -> Option<Box<[u8]>>,
    ) -> Option<FillFunding> {
        let entry_len = data.len();
        if self.bound == 0 || !self.can_admit_len(entry_len) {
            return None;
        }
        if matches!(shape, FillShape::Complete) && self.try_insert_zero(ino, data, generation).is_some() {
            return Some(FillFunding::Local);
        }
        let extension = match shape {
            // The forward caller installs only into a vacant slot, so it
            // never reaches the ordinary extension or replacement policy.
            FillShape::Complete => Ok(None),
            #[cfg(test)]
            FillShape::Forward(_) => Ok(None),
            FillShape::Window(page) => self.try_extend_windows(ino, page, data, generation),
            FillShape::EofTail(_) => local_extension(self.try_pair_eof_tail(ino, shape, data, generation)),
        };
        if let Some(funded) = extension.ok()? {
            return Some(funded);
        }
        let window = shape.page();
        let limit = self.entry_limit();
        if window.is_none() && self.can_expand_for(ino) {
            if let Some(tables) = self.fund_return(ino, entry_len) {
                self.recent_fills = 0;
                self.install_copy(ino, shape, data.into(), generation, Some(tables));
                self.stats.slot_expansions = self.stats.slot_expansions.saturating_add(1);
                return Some(FillFunding::Local);
            }
            // Normal replacement can still succeed without growing.
            self.stats.slot_fallbacks = self.stats.slot_fallbacks.saturating_add(1);
        }
        let mut tables = if self.budget.is_some() {
            Some(self.prepare_tables(ino)?)
        } else {
            None
        };
        let table_bytes = tables.as_ref().map_or(0, |tables| tables.bytes);
        let remaining = self.max_bytes.checked_sub(table_bytes + entry_len)?;
        let old_tables = tables.as_ref().map_or(0, |_| self.table_bytes());
        // A mixed byte allowance requires stable table charge as well
        // as payload pressure below the entry limit.
        let byte_pressure = matches!(shape, FillShape::Complete)
            && self.data.len() < limit
            && self.current_bytes > remaining
            && table_bytes == old_tables
            && self.current_bytes <= self.max_bytes - table_bytes;
        if window.is_none()
            && (self.data.len() >= limit || self.current_bytes > remaining)
            && self.bypass_cold_file(ino, generation, entry_len, byte_pressure)
        {
            self.stats.scan_bypasses = self.stats.scan_bypasses.saturating_add(1);
            self.stats.scan_bypassed_fill_bytes = self.stats.scan_bypassed_fill_bytes.saturating_add(entry_len as u64);
            return None;
        }
        let smaller_tail_return = byte_pressure && !self.data.contains_key(&ino)
            && self.hot_scan.exhausted_smaller_tail_return(ino, generation, entry_len);
        // Fund the final payload and both tables before evicting any victim.
        // A refused refill leaves the current queue and second chances intact.
        let before = self.current_bytes + old_tables;
        if matches!(shape, FillShape::Complete) && self.data.len() < limit
            && self.shifted_pair.is_some() && self.current_bytes > remaining && !self.data.contains_key(&ino)
        {
            if let Some(funding) = self.admit_by_trimming_shift(ino, data, generation, remaining, old_tables, &mut tables) {
                return Some(funding);
            }
        }
        // A successful trim funds the entire new entry from held credit.
        // Keep that credit until insertion, then release the surplus below.
        if self.current_bytes > remaining && self.data.len() < limit && !self.data.contains_key(&ino) {
            self.trim_clock_head(entry_len, table_bytes.saturating_sub(old_tables));
        }
        let victims = self.refill_victim_bytes(ino, remaining);
        let after = self.current_bytes - victims + entry_len + table_bytes;
        let growth = after.saturating_sub(before);
        let mut funding = FillFunding::Local;
        let mut prepared = None;
        if growth != 0 {
            if let Some(ReadCacheBudget(governor, dataset)) = &self.budget {
                if governor
                    .admit_for_partition(*dataset, BudgetCategory::DataCache, growth as u64)
                    .is_err()
                {
                    self.stats.refill_budget_denied_bytes = self.stats.refill_budget_denied_bytes.saturating_add(growth as u64);
                    let recipient = *dataset;
                    let key = RefusedFill { ino, generation, window, bytes: entry_len };
                    funding = self.try_sibling_growth(recipient, key, growth, || {
                        prepared = prepare_sibling_payload(data);
                        prepared.is_some()
                    })?;
                }
            }
        }

        let mut removed = 0;
        if let Some(bytes) = self.discard(ino) {
            removed += bytes;
            self.order.retain(|&i| i != ino);
        }
        let recent = self.recent_fills;
        let cold_file = self.order.front().copied().filter(|id| {
            self.file_returns.is_some() && self.budget.is_some() && window.is_none()
                && self.data.len() == limit && self.data[id].layout == CopyLayout::Complete
        });
        let mut rotated = None;
        // Existing byte headroom can pay part of the incoming width.
        // Never age extra survivors when the refill borrows sibling credit.
        let mut handoff = smaller_tail_return && matches!(funding, FillFunding::Local);
        let mut aged = 0;
        while self.data.len() >= limit || self.current_bytes > remaining {
            let (bytes, passed) = self.evict();
            if handoff {
                // The qualifying refill passes the hot head only on
                // its way to the first of the smaller cold victims.
                if rotated.is_none() {
                    aged = passed;
                } else if passed != 0 {
                    handoff = false;
                }
                handoff &= bytes < entry_len;
            }
            rotated = Some(passed);
            self.stats.evictions = self.stats.evictions.saturating_add(1);
            self.stats.evicted_bytes = self.stats.evicted_bytes.saturating_add(bytes as u64);
            removed += bytes;
        }
        if removed != victims {
            // A disagreement must not let a copy spend unreserved credit.
            self.release(removed + growth);
            debug_assert_eq!(removed, victims);
            return None;
        }
        if let (Some(history), Some(passed)) = (&mut self.file_returns, rotated) {
            if passed != 0 || self.data.len() + 1 != limit {
                *history = FileReturns::default();
            } else if let Some(id) = cold_file {
                let lost = history.remember(id);
                self.stats.file_history_losses = self.stats.file_history_losses.saturating_add(lost);
            }
        }
        // If we are still full after an eviction, this refill had exactly
        // one victim. Never reorder between victims of the same refill.
        self.recent_fills = match rotated {
            Some(passed) if self.data.len() + 1 == limit && self.budget.is_some() && window.is_none() => {
                self.keep_recent_last(recent, passed)
            }
            _ => 0,
        };
        if handoff && aged != 0 {
            self.finish_smaller_tail_handoff(aged, entry_len);
        }
        self.install_copy(ino, shape, prepared.unwrap_or_else(|| data.into()), generation, tables);
        self.release(before.saturating_sub(after));
        Some(funding)
    }

    fn install_copy(
        &mut self,
        ino: u64,
        shape: FillShape,
        bytes: Box<[u8]>,
        generation: u64,
        tables: Option<TableRefill>,
    ) {
        #[cfg(test)]
        let len = bytes.len();
        self.install_entry(ino, ReadCacheEntry {
            bytes,
            page: shape.page().unwrap_or(0),
            back_pages: match shape {
                #[cfg(test)]
                FillShape::Forward(_) => (1_u16 << (len / PAGE_BYTES)) - 2,
                _ => 0,
            },
            layout: match shape {
                FillShape::Complete => CopyLayout::Complete,
                FillShape::Window(_) => CopyLayout::Window,
                #[cfg(test)]
                FillShape::Forward(_) => CopyLayout::Window,
                FillShape::EofTail(_) => CopyLayout::EofTail,
            },
            generation,
            chances: 0,
        }, tables);
    }

    // Spend only spare local slots and table credit. Leave replacement
    // and sibling funding to ordinary admission if the compact copy won't fit.
    fn try_insert_zero(&mut self, ino: u64, data: &[u8], generation: u64) -> Option<()> {
        let len = data.len();
        let ReadCacheBudget(governor, dataset) = self.budget.as_ref()?;
        if len < PAGE_BYTES || data[0] != 0 || self.data.len() >= self.bound
            || self.data.contains_key(&ino) || data != WHOLE_FILE_ZEROS.get(..len)?
        {
            return None;
        }
        let tables = self.prepare_tables(ino)?;
        if self.current_bytes + tables.bytes > self.max_bytes {
            return None;
        }
        let old_tables = self.table_bytes();
        let growth = tables.bytes.saturating_sub(old_tables);
        if growth != 0 {
            governor.admit_for_partition(*dataset, BudgetCategory::DataCache, growth as u64).ok()?;
        }
        let released = old_tables.saturating_sub(tables.bytes);
        self.recent_fills = 0;
        self.install_entry(ino, ReadCacheEntry {
            bytes: Box::default(), generation, page: len as u32, back_pages: 0,
            layout: CopyLayout::CompleteZero, chances: 0,
        }, Some(tables));
        self.release(released);
        Some(())
    }

    fn install_entry(&mut self, ino: u64, entry: ReadCacheEntry, tables: Option<TableRefill>) {
        let table_bytes = tables.as_ref().map_or(0, |tables| tables.bytes);
        if let Some(TableRefill { data, order, .. }) = tables {
            if let Some(mut data) = data {
                data.extend(self.data.drain());
                self.data = data;
            }
            if let Some(mut order) = order {
                order.append(&mut self.order);
                self.order = order;
            }
        }
        self.current_bytes += entry.bytes.len();
        self.data.insert(ino, entry);
        self.order.push_back(ino);
        self.hot_scan.reset();
        debug_assert!(self.budget.is_none() || self.table_bytes() == table_bytes);
    }

    fn finish_smaller_tail_handoff(&mut self, aged: usize, width: usize) {
        let Some(cold) = self.order.len().checked_sub(aged) else { return };
        if !self.order.iter().skip(cold).all(|id| {
            let entry = &self.data[id];
            entry.layout == CopyLayout::Complete && entry.bytes.len() == width
                && entry.chances == MAX_CHANCES - 1
        }) {
            return;
        }
        // The returned copy has paid its full charge. Let the old head
        // drain before the clock reaches this new fill. These old files
        // can still earn chances on hits.
        for id in self.order.iter().skip(cold) {
            self.data.get_mut(id).expect("queue tracks resident entries").chances = 0;
        }
    }

    // The clock moved older survivors behind the recent fills. Put the
    // two runs back in age order before appending the new inode. If the
    // victim or a survivor was itself a recent fill, start a new run.
    fn keep_recent_last(&mut self, recent: usize, passed: usize) -> usize {
        let Some(start) = self.order.len().checked_sub(recent + passed) else { return 1 };
        if recent != 0 && passed != 0 {
            self.order.make_contiguous()[start..].rotate_left(recent);
        }
        recent + 1
    }

    fn trim_clock_head(&mut self, payload: usize, tables: usize) {
        let Some(&head) = self.order.front() else { return };
        let entry = self.data.get_mut(&head).expect("queue tracks resident entries");
        let Some(saved) = entry.trim_to_pair(payload, tables) else { return };
        self.current_bytes -= saved;
        self.order.rotate_left(1);
        self.hot_scan.reset();
        // The discarded slots no longer provide evidence for paid growth.
        self.forget_window_hint(head);
        self.stats.window_trims = self.stats.window_trims.saturating_add(1);
        self.stats.window_trim_bytes = self.stats.window_trim_bytes.saturating_add(saved as u64);
    }

    fn refill_victim_bytes(&self, ino: u64, remaining: usize) -> usize {
        let replaced = self.data.get(&ino);
        let mut removed = replaced.map_or(0, |entry| entry.bytes.len());
        let mut count = self.data.len() - usize::from(replaced.is_some());
        let limit = self.entry_limit();
        let need_victim = |count, removed| {
            count >= limit || self.current_bytes - removed > remaining
        };
        if !need_victim(count, removed) {
            return removed;
        }
        // A complete pass removes the zero-chance entries and ages the
        // rest by one. Price those passes without mutating an unfunded
        // queue. Ignore the entry being replaced on every pass.
        let entries = (0..=MAX_CHANCES).flat_map(|chances| {
            self.order.iter().filter_map(move |id| {
                if *id == ino {
                    return None;
                }
                let entry = &self.data[id];
                (entry.chances == chances).then_some(entry)
            })
        });
        for entry in entries {
            count -= 1;
            removed += entry.bytes.len();
            if !need_victim(count, removed) {
                break;
            }
        }
        removed
    }

    // Return the victim weight and the number of entries moved to the back.
    fn evict(&mut self) -> (usize, usize) {
        // Each pass spends one chance per survivor. Even a completely
        // hot queue has an evictable head after two passes.
        let limit = self.order.len() * usize::from(MAX_CHANCES);
        for passed in 0..limit {
            let oldest = self.order.pop_front().expect("occupied cache has a victim");
            let entry = self
                .data
                .get_mut(&oldest)
                .expect("queue tracks resident entries");
            if entry.chances == 0 {
                return (self.discard(oldest).expect("queue tracks resident entries"), passed);
            }
            entry.chances -= 1;
            self.order.push_back(oldest);
        }
        let oldest = self.order.pop_front().expect("occupied cache has a victim");
        (self.discard(oldest).expect("queue tracks resident entries"), limit)
    }

    pub(super) fn note_fixed_metadata_reply(&mut self, ino: u64, now: std::time::Instant) {
        self.fixed_metadata_reply = Some((ino, now));
    }

    fn recent_fixed_demand(&self, ino: u64, start: std::time::Instant) -> Option<FixedPageDemand> {
        let recent = |seen| start.checked_duration_since(seen)
            .is_some_and(|age| age < FIXED_PAGE_HOT_INTERVAL);
        if self.fixed_page_hit.is_some_and(recent) {
            Some(FixedPageDemand::Payload)
        } else {
            self.fixed_metadata_reply.is_some_and(|(other, seen)| other != ino && recent(seen))
                .then_some(FixedPageDemand::Metadata)
        }
    }

    #[cfg(target_os = "linux")]
    fn get_hosted_with_end(&mut self, ino: u64, offset: u64, size: u32,
                           minimum_generation: u64, through_eof: bool) -> Option<HostedRead> {
        let reply = self.hosted.as_mut()?.lookup(ino, offset, size, minimum_generation, through_eof);
        if let Some(hit) = &reply {
            let n = hit.range().len() as u64;
            self.stats.hits = self.stats.hits.saturating_add(1);
            self.stats.hit_bytes = self.stats.hit_bytes.saturating_add(n);
            if hit.is_window() {
                self.stats.window_hits = self.stats.window_hits.saturating_add(1);
                self.stats.window_hit_bytes = self.stats.window_hit_bytes.saturating_add(n);
            }
        } else {
            self.stats.misses = self.stats.misses.saturating_add(1);
            self.stats.miss_requested_bytes = self.stats.miss_requested_bytes.saturating_add(u64::from(size));
        }
        reply
    }

    /// The caller authorizes this exact generation by the normal inode
    /// coherence rule before probing, and drops the lock before submission.
    #[cfg(target_os = "linux")]
    pub(crate) fn probe_hosted(
        cache: &Mutex<Self>, ino: u64, offset: u64, size: u32, through_eof: bool,
        sample: impl FnOnce() -> (std::time::Duration, Option<std::time::Instant>),
    ) -> Option<ReadProbe<'_, HostedRead>> {
        Self::probe_with(cache, ino, offset, size, through_eof,
            |state| state.get_hosted_with_end(ino, offset, size, LIVE_HISTORY_TAG, through_eof), sample)
    }

    pub(super) fn probe<T: AsRef<[u8]>>(
        cache: &Mutex<Self>,
        ino: u64,
        offset: u64,
        size: u32,
        through_eof: bool,
        copy_hit: impl FnOnce(&[u8]) -> T,
        sample: impl FnOnce() -> (std::time::Duration, Option<std::time::Instant>),
    ) -> Option<ReadProbe<'_, T>> {
        Self::probe_with(cache, ino, offset, size, through_eof,
            |state| state.get_with_end(ino, offset, size, LIVE_HISTORY_TAG, through_eof, copy_hit), sample)
    }

    fn probe_with<T: AsRef<[u8]>>(
        cache: &Mutex<Self>,
        ino: u64,
        offset: u64,
        size: u32,
        through_eof: bool,
        lookup: impl FnOnce(&mut Self) -> Option<T>,
        sample: impl FnOnce() -> (std::time::Duration, Option<std::time::Instant>),
    ) -> Option<ReadProbe<'_, T>> {
        let (slot, window, recent_fixed_demand) = {
            let mut state = cache.lock().ok()?;
            if let Some(data) = lookup(&mut state) {
                let (spent, page_start) = sample();
                if let Some(start) = page_start.filter(|_| !data.as_ref().is_empty()) {
                    state.fixed_page_hit = Some(start);
                }
                state.record_probe_time(true, spent);
                return Some(ReadProbe::Hit(data, spent));
            }
            let window = if through_eof && size != 0 {
                state.repeated_window(ino, offset, size, LIVE_HISTORY_TAG)
            } else {
                None
            };
            // No other miss can become a whole-file or repeated-window fill.
            let slot = if size != 0 && (offset == 0 || window.is_some()) {
                state.reserve_fill(ino)
            } else {
                None
            };
            let (spent, page_start) = sample();
            state.record_probe_time(false, spent);
            let recent_fixed_demand = page_start.and_then(|start| state.recent_fixed_demand(ino, start));
            (slot, window, recent_fixed_demand)
        };
        Some(ReadProbe::Miss {
            ticket: slot.map(|slot| FillTicket { cache, slot: Some(slot) }),
            window,
            recent_fixed_demand,
        })
    }

    fn reserve_fill(&mut self, inode: u64) -> Option<usize> {
        if let Some(slot) = self.pending_fills.iter().position(Option::is_none) {
            self.pending_fills[slot] = Some(PendingFill { inode, revoked: false });
            Some(slot)
        } else {
            self.stats.fill_tickets_full = self.stats.fill_tickets_full.saturating_add(1);
            None
        }
    }

    fn revoke_fills(&mut self, inode: Option<u64>) {
        for pending in self.pending_fills.iter_mut().flatten() {
            if !pending.revoked && inode.is_none_or(|ino| ino == pending.inode) {
                pending.revoked = true;
                self.stats.fill_tickets_revoked = self.stats.fill_tickets_revoked.saturating_add(1);
            }
        }
    }

    /// Revoke pending fills and remove derived data after an inode change.
    pub fn invalidate(&mut self, ino: u64) {
        self.revoke_fills(Some(ino));
        self.evict_inode(ino);
    }

    /// At the ordinary write publication point, reconcile the resident
    /// complete or packed copy with the full accepted payload, or evict it.
    pub(super) fn publish_overwrite(&mut self, ino: u64, start: u64, data: &[u8]) {
        #[cfg(target_os = "linux")]
        if self.hosted.is_some() {
            self.invalidate(ino);
            return;
        }
        self.revoke_fills(Some(ino));
        let refreshed = self.data.get_mut(&ino).and_then(|entry| {
            match entry.layout {
                CopyLayout::Complete => entry.refresh_complete(start, data).map(|copied| (copied, true)),
                CopyLayout::CompleteZero => {
                    // This copy has no bytes to refresh. Keep its old EOF only
                    // if the entire accepted write is zero and inside it.
                    let len = data.len();
                    (!data.is_empty() && len <= MAX_OVERWRITE_REFRESH
                        && start.checked_add(len as u64).is_some_and(|end| end <= u64::from(entry.page))
                        && data == &WHOLE_FILE_ZEROS[..len])
                        .then_some((0, false))
                }
                _ => entry.refresh_cluster(start, data).map(|copied| (copied, false)),
            }
        });
        if let Some((copied, complete)) = refreshed {
            if complete {
                self.stats.file_refreshes = self.stats.file_refreshes.saturating_add(1);
                self.stats.file_refresh_bytes = self.stats.file_refresh_bytes.saturating_add(copied as u64);
            } else if copied != 0 {
                self.stats.window_refreshes = self.stats.window_refreshes.saturating_add(1);
                self.stats.window_refresh_bytes = self.stats.window_refresh_bytes.saturating_add(copied as u64);
            }
            self.forget_inode_demand(ino);
        } else {
            self.evict_inode(ino);
        }
    }

    /// Publish an engine-accepted, bounded keep-size punch, or evict the copy.
    pub(super) fn publish_punch(&mut self, ino: u64, start: u64, len: u64, eof: u64) {
        #[cfg(target_os = "linux")]
        if self.hosted.is_some() {
            self.invalidate(ino);
            return;
        }
        self.revoke_fills(Some(ino));
        let refreshed = self.data.get_mut(&ino).is_some_and(|entry| {
            if entry.layout != CopyLayout::Complete || entry.bytes.len() as u64 != eof
                || len == 0 || len > MAX_OVERWRITE_REFRESH as u64
            {
                return false;
            }
            let Ok(start) = usize::try_from(start) else { return false; };
            let Some(end) = start.checked_add(len as usize) else { return false; };
            let Some(slice) = entry.bytes.get_mut(start..end) else { return false; };
            slice.fill(0);
            true
        });
        if refreshed {
            self.stats.file_refreshes = self.stats.file_refreshes.saturating_add(1);
            self.stats.file_refresh_bytes = self.stats.file_refresh_bytes.saturating_add(len);
            self.forget_inode_demand(ino);
        } else {
            self.evict_inode(ino);
        }
    }

    fn forget_inode_demand(&mut self, ino: u64) {
        self.forget_window_hint(ino);
        self.denied.forget(ino);
        if let Some(history) = &mut self.file_returns {
            history.take(ino);
        }
        self.hot_scan.forget(ino);
    }

    /// Remove derived data without changing which reads may fill. Ordinary
    /// close without KEEP_CACHE can evict a copy while another handle reads.
    pub(super) fn evict_inode(&mut self, ino: u64) {
        self.forget_inode_demand(ino);
        #[cfg(target_os = "linux")]
        if let Some(hosted) = &mut self.hosted {
            if let Some(bytes) = hosted.remove(ino) {
                self.stats.invalidations = self.stats.invalidations.saturating_add(1);
                self.stats.invalidated_bytes = self.stats.invalidated_bytes.saturating_add(bytes as u64);
            }
            return;
        }
        if let Some(bytes) = self.discard(ino) {
            self.stats.invalidations = self.stats.invalidations.saturating_add(1);
            self.stats.invalidated_bytes = self.stats.invalidated_bytes.saturating_add(bytes as u64);
            let tables = if self.data.is_empty() {
                self.release_tables()
            } else {
                self.order.retain(|&i| i != ino);
                0
            };
            self.release(bytes + tables);
        }
    }

    fn discard(&mut self, ino: u64) -> Option<usize> {
        let removed = self.data.remove(&ino)?;
        if self.shifted_pair == Some(ino) {
            self.shifted_pair = None;
        }
        self.recent_fills = 0;
        self.hot_scan.reset();
        if removed.layout.clustered() || removed.layout.triple_order().is_some() {
            if let Some(hint) = self.window_misses.iter_mut().flatten().find(|hint| hint.ino == ino) {
                hint.displaced_len = 0;
                hint.displaced.fill(0);
                hint.seen.fill(0);
            }
        }
        let bytes = removed.bytes.len();
        drop(removed);
        self.current_bytes -= bytes;
        Some(bytes)
    }

    /// Remove every derived read entry after a dataset generation
    /// replacement such as snapshot rollback.
    pub fn clear(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(hosted) = &mut self.hosted {
            let (count, bytes) = hosted.clear();
            self.stats.invalidations = self.stats.invalidations.saturating_add(count);
            self.stats.invalidated_bytes = self.stats.invalidated_bytes.saturating_add(bytes);
        }
        self.revoke_fills(None);
        self.fixed_page_hit = None;
        self.fixed_metadata_reply = None;
        self.stats.invalidations = self.stats.invalidations.saturating_add(self.data.len() as u64);
        self.denied.clear();
        if let Some(history) = &mut self.file_returns {
            *history = FileReturns::default();
        }
        self.recent_fills = 0;
        self.hot_scan.reset();
        self.shifted_pair = None;
        self.window_misses.fill(None);
        self.summaries.fill(None);
        self.next_candidate = 0;
        let tables = self.release_tables();
        let bytes = std::mem::take(&mut self.current_bytes);
        self.stats.invalidated_bytes = self.stats.invalidated_bytes.saturating_add(bytes as u64);
        self.release(bytes + tables);
    }

    fn release_tables(&mut self) -> usize {
        let bytes = self.table_bytes();
        self.data = Entries::default();
        self.order = VecDeque::new();
        bytes
    }

    #[cfg(test)]
    pub(crate) fn table_capacities(&self) -> (usize, usize) {
        (self.data.capacity(), self.order.capacity())
    }

    /// Return the inode ids represented by the current derived cache.
    #[must_use]
    pub fn inode_ids(&self) -> Vec<u64> {
        #[cfg(target_os = "linux")]
        if let Some(hosted) = &self.hosted { return hosted.inode_ids().collect(); }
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
    fn fixed_pending_gauge_counts_independent_worker_lifetimes() {
        let cache = Arc::new(Mutex::new(ReadCache::new(4)));
        let first = PendingFixedRead::start(Arc::clone(&cache), false);
        let second = PendingFixedRead::start(Arc::clone(&cache), true);
        assert_eq!(cache.lock().unwrap().sample().history.fixed_reads_pending, 2);
        drop(second);
        assert_eq!(cache.lock().unwrap().sample().history.fixed_reads_pending, 1);
        drop(first);
        let sample = cache.lock().unwrap().sample();
        assert_eq!(sample.history.fixed_reads_pending, 0);
        assert_eq!(sample.activity.fixed_reads_deferred, 2);
        assert_eq!(sample.activity.fixed_reads_deferred_metadata, 1);
    }

    #[test]
    fn fixed_read_activity_survives_without_retaining_a_pending_gauge() {
        let cache = Arc::new(Mutex::new(ReadCache::new(4)));
        let pending = PendingFixedRead::start(Arc::clone(&cache), true);
        let mut state = cache.lock().unwrap();
        state.record_fixed_read_busy();
        for reason in [FixedReadRefusal::PoolWorkerCredit, FixedReadRefusal::HostWorkerCredit,
                       FixedReadRefusal::WorkerUnconfigured, FixedReadRefusal::Unavailable] {
            state.record_fixed_read_refusal(reason);
        }
        let mut sample = state.sample();
        assert_eq!(sample.history.fixed_reads_pending, 1);
        assert_eq!(sample.activity.fixed_reads_deferred, 1);
        assert_eq!(sample.activity.fixed_reads_inline_busy, 1);
        assert_eq!(sample.activity.fixed_reads_inline_unavailable, 4);
        assert_eq!(sample.activity.fixed_reads_inline_pool_credit, 1);
        assert_eq!(sample.activity.fixed_reads_inline_host_credit, 1);
        assert_eq!(sample.activity.fixed_reads_inline_unconfigured, 1);
        assert_eq!(state.used_bytes(), 0);
        drop(state);
        drop(pending);
        sample.history = cache.lock().unwrap().sample().history;
        assert_eq!(sample.history.fixed_reads_pending, 0);
        sample.dataset = Some([7; 16].into());
        let mut report = ReadCacheReport::default();
        report.include(sample);
        let (key, row) = report.uncharged_history(&[]).next().unwrap();
        assert_eq!(key, [7; 16].into());
        assert_eq!(row.activity.fixed_reads_deferred, 1);
        assert_eq!(row.activity.fixed_reads_deferred_metadata, 1);
        assert_eq!(report.pool.activity.fixed_reads_deferred_metadata, 1);
        assert_eq!(row.history.fixed_reads_pending, 0);
        let retired = sample.activity.plus(sample.activity);
        assert_eq!(retired.fixed_reads_deferred, 2);
        assert_eq!(retired.fixed_reads_deferred_metadata, 2);
        assert_eq!(retired.fixed_reads_inline_busy, 2);
        assert_eq!(retired.fixed_reads_inline_unavailable, 8);
        assert_eq!(retired.fixed_reads_inline_pool_credit, 2);
        assert_eq!(retired.fixed_reads_inline_host_credit, 2);
        assert_eq!(retired.fixed_reads_inline_unconfigured, 2);
    }

    #[test]
    fn detailed_read_cache_distinguishes_charged_history_active_and_idle_rows() {
        let governor = Governor::mounted_read_cache();
        let category = BudgetCategory::DataCache;
        let charged = BudgetPartitionKey::from_bytes([1; 16]);
        governor.admit_for_partition(charged, category, 4096).unwrap();
        let charges = governor.partition_charges(category);
        let mut report = ReadCacheReport::default();
        for (byte, hits, hints) in [(1, 0, 0), (2, 2, 1), (3, 3, 0), (4, 0, 0)] {
            let mut sample = ReadCacheSample { dataset: Some([byte; 16].into()), ..ReadCacheSample::default() };
            sample.activity.hits = hits;
            sample.history.detailed_files = hints;
            report.include(sample);
        }
        let rows: Vec<_> = report.uncharged_activity(&charges).map(|(key, row)| (key, row.activity.hits)).collect();
        assert_eq!(rows, vec![([3; 16].into(), 3)]);
        assert_eq!(report.uncharged_history(&charges).map(|(key, _)| key).collect::<Vec<_>>(), vec![[2; 16].into()]);
        assert_eq!(report.idle_datasets(&charges).collect::<Vec<_>>(), vec![[4; 16].into()]);
        assert_eq!(report.pool.activity.hits, 5);
    }

    #[test]
    fn pending_fills_appear_for_an_uncharged_dataset() {
        let cache = Mutex::new(ReadCache::new(4));
        let pending = FillTicket::reserve(&cache, 1).unwrap();
        let mut sample = cache.lock().unwrap().sample();
        sample.dataset = Some([7; 16].into());
        let mut report = ReadCacheReport::default();
        report.include(sample);
        assert_eq!(report.pool.history.pending_fills, 1);
        let (key, row) = report.uncharged_history(&[]).next().unwrap();
        assert_eq!(key, [7; 16].into());
        assert_eq!(row.history.pending_fills, 1);
        drop(pending);
        assert_eq!(cache.lock().unwrap().sample().history.pending_fills, 0);
    }

    #[test]
    fn owned_fill_ticket_keeps_the_same_revocable_slot() {
        let cache = Arc::new(Mutex::new(ReadCache::new(4)));
        let ticket = FillTicket::reserve(&cache, 1).unwrap().into_owned(&cache);
        let sibling = FillTicket::reserve(&cache, 2).unwrap().into_owned(&cache);
        {
            let mut state = cache.lock().unwrap();
            assert_eq!(state.sample().history.pending_fills, 2);
            state.revoke_fills(Some(1));
        }
        ticket.install(None, b"old");
        sibling.install(None, b"current");
        let state = cache.lock().unwrap();
        assert_eq!(state.sample().history.pending_fills, 0);
        assert!(!state.data.contains_key(&1));
        assert!(state.data.contains_key(&2));
    }

    #[test]
    fn metadata_reply_only_signals_recent_demand_for_another_inode() {
        let mut cache = ReadCache::new(4);
        let now = std::time::Instant::now();
        cache.note_fixed_metadata_reply(8, now);
        assert_eq!(cache.recent_fixed_demand(7, now), Some(FixedPageDemand::Metadata));
        assert_eq!(cache.recent_fixed_demand(8, now), None);
        assert_eq!(cache.recent_fixed_demand(7, now - std::time::Duration::from_millis(1)), None);
        assert_eq!(cache.recent_fixed_demand(7, now + FIXED_PAGE_HOT_INTERVAL), None);
        cache.fixed_page_hit = Some(now);
        assert_eq!(cache.recent_fixed_demand(7, now), Some(FixedPageDemand::Payload));
        cache.clear();
        assert_eq!(cache.recent_fixed_demand(7, now), None);
    }

    #[test]
    fn forward_fill_needs_local_room_and_a_live_ticket() {
        let data = [13; 8 * PAGE_BYTES];
        let page = 5;
        let offset = u64::from(page) * WINDOW_UNIT;
        for (limit, expected) in [
            (16 * PAGE_BYTES, data.len()), (4 * PAGE_BYTES, 3 * PAGE_BYTES),
            (2 * PAGE_BYTES, PAGE_BYTES),
        ] {
            let governor = Governor::mounted_read_cache();
            let home = [1; 16].into();
            let mut state = ReadCache::with_byte_limit(1, limit);
            assert!(state.set_budget(governor.clone(), home));
            let cache = Mutex::new(state);
            let old = FillTicket::reserve(&cache, 7).unwrap();
            cache.lock().unwrap().invalidate(7);
            old.install_forward(page, &data);
            assert_eq!(governor.total_used(), 0);
            assert_eq!(cache.lock().unwrap().stats.forward_fill_attempts, 0);
            FillTicket::reserve(&cache, 7).unwrap().install_forward(page, &data);
            let mut state = cache.into_inner().unwrap();
            assert_eq!(state.used_bytes(), expected);
            assert_eq!(state.stats.window_fill_bytes, expected as u64);
            assert_eq!(state.stats.forward_fill_attempts, 1);
            assert_eq!(state.stats.forward_fill_fallbacks, u64::from(expected == PAGE_BYTES));
            assert_eq!(state.stats.forward_extra_offered_bytes, (data.len() - PAGE_BYTES) as u64);
            assert_eq!(state.stats.forward_extra_retained_bytes, (expected - PAGE_BYTES) as u64);
            let summed = state.stats.plus(state.stats);
            assert_eq!(summed.forward_fill_attempts, 2);
            assert_eq!(summed.forward_fill_fallbacks, 2 * state.stats.forward_fill_fallbacks);
            assert_eq!(summed.forward_extra_offered_bytes, 2 * state.stats.forward_extra_offered_bytes);
            assert_eq!(summed.forward_extra_retained_bytes, 2 * state.stats.forward_extra_retained_bytes);
            assert_eq!(state.stats.sibling_grants, 0);
            assert_eq!(governor.total_used(), (expected + state.table_bytes()) as u64);
            assert_eq!(state.get_through_eof(7, offset, PAGE_BYTES as u32, 0).unwrap(), &data[..PAGE_BYTES]);
            assert_eq!(state.get_through_eof(7, offset + expected as u64, 1, 0), None);
            state.invalidate(7);
            assert_eq!(governor.total_used(), 0);
        }
    }

    #[test]
    fn failed_forward_payload_returns_table_and_prefix_credit_before_demand() {
        let governor = Governor::mounted_read_cache();
        let home = [1; 16].into();
        let category = BudgetCategory::DataCache;
        let mut state = ReadCache::with_byte_limit(4, 16 * PAGE_BYTES);
        assert!(state.set_budget(governor.clone(), home));
        // Force a table rebuild while the old copies remain resident.
        for ino in 1..=3 {
            state.insert(ino, [ino as u8; PAGE_BYTES], LIVE_HISTORY_TAG);
        }
        let held = governor.partition_used(home, category);
        let tables = state.prepare_tables(4).unwrap().bytes - state.table_bytes();
        assert!(tables > 0);
        let cache = Mutex::new(state);
        let offered = [0x94; 8 * PAGE_BYTES];
        let mut attempted = false;
        FillTicket::reserve(&cache, 4).unwrap().install_forward_with(3, &offered, |selected| {
            attempted = true;
            assert_eq!(selected, &offered);
            assert_eq!(governor.total_used(), held + tables as u64 + selected.len() as u64);
            None
        });
        let mut state = cache.into_inner().unwrap();
        assert!(attempted);
        let sample = state.sample();
        assert_eq!(sample.history.pending_fills, 0);
        assert_eq!(sample.activity.forward_fill_attempts, 1);
        assert_eq!(sample.activity.forward_fill_fallbacks, 1);
        assert_eq!(sample.activity.forward_extra_retained_bytes, 0);
        assert_eq!(sample.activity.evictions, 0);
        assert_eq!(sample.activity.sibling_grants, 0);
        assert_eq!(sample.residency.whole_files, 3);
        assert_eq!(sample.residency.windows, 1);
        assert_eq!(governor.total_used(), held + tables as u64 + WINDOW_UNIT);
        assert_eq!(governor.partition_used(home, category), (state.used_bytes() + state.table_bytes()) as u64);
        assert_eq!(state.get_through_eof(4, 3 * WINDOW_UNIT, PAGE_BYTES as u32, 0).unwrap(), &offered[..PAGE_BYTES]);
        assert_eq!(state.get_through_eof(4, 4 * WINDOW_UNIT, PAGE_BYTES as u32, 0), None);
        for ino in 1..=3 {
            assert_eq!(state.get(ino).unwrap(), &[ino as u8; PAGE_BYTES]);
        }
        state.clear();
        assert_eq!(governor.total_used(), 0);
    }

    #[test]
    fn forward_fill_leaves_room_for_each_vacant_demand_slot() {
        let governor = Governor::mounted_read_cache();
        let home = [1; 16].into();
        let mut state = ReadCache::with_byte_limit(5, 9 * PAGE_BYTES);
        assert!(state.set_budget(governor.clone(), home));
        state.insert(1, [1; PAGE_BYTES], LIVE_HISTORY_TAG);
        let cache = Mutex::new(state);
        FillTicket::reserve(&cache, 7).unwrap().install_forward(4, &[13; 8 * PAGE_BYTES]);
        let mut state = cache.into_inner().unwrap();
        assert_eq!(state.stats.forward_extra_retained_bytes, 3 * WINDOW_UNIT);
        for ino in 8..11 {
            state.fill(ino, Some(4), &[9; PAGE_BYTES], LIVE_HISTORY_TAG);
        }
        assert_eq!(state.order, [1, 7, 8, 9, 10]);
        assert_eq!(state.used_bytes(), 8 * PAGE_BYTES);
        assert_eq!(state.stats.evictions, 0);
        assert_eq!(governor.total_used(), (state.used_bytes() + state.table_bytes()) as u64);
    }

    #[test]
    fn forward_first_hits_count_each_extra_page_until_its_layout_changes() {
        let budget = Governor::mounted_read_cache();
        let mut state = ReadCache::new(4);
        assert!(state.set_budget(budget, [1; 16].into()));
        let cache = Mutex::new(state);
        let data = [13; 4 * PAGE_BYTES];
        FillTicket::reserve(&cache, 7).unwrap().install_forward(4, &data);
        let mut state = cache.into_inner().unwrap();
        let demand = 4 * WINDOW_UNIT;
        assert_eq!(size_of::<ReadCacheEntry>(), 32);
        let mut read = |offset, size, first_hits| {
            assert_eq!(state.get_through_eof(7, offset, size, 0), Some(vec![13; size as usize]));
            assert_eq!(state.stats.forward_extra_pages_first_hit, first_hits);
        };
        read(demand, PAGE_BYTES as u32, 0);
        read(demand + WINDOW_UNIT, 0, 0);
        read(demand + WINDOW_UNIT - 1, 2, 1);
        read(demand + 2 * WINDOW_UNIT - 1, 2, 2);
        read(demand + WINDOW_UNIT, PAGE_BYTES as u32, 2);
        assert!(state.get_through_eof(7, demand + 3 * WINDOW_UNIT, PAGE_BYTES as u32 + 1, 0).is_none());
        // The independently demanded header changes the layout to PageAndBody.
        state.fill(7, Some(0), &[13; PAGE_BYTES], LIVE_HISTORY_TAG);
        assert_eq!(state.data[&7].layout, CopyLayout::PageAndBody);
        assert_eq!(state.get_through_eof(7, demand + 3 * WINDOW_UNIT, 1, 0), Some(vec![13]));
        assert_eq!(state.stats.forward_extra_pages_first_hit, 2);
        assert_eq!(state.stats.plus(state.stats).forward_extra_pages_first_hit, 4);
        state.invalidate(7);
        state.fill(7, Some(4), &data, LIVE_HISTORY_TAG);
        assert_eq!(state.get_through_eof(7, demand + WINDOW_UNIT, 1, 0), Some(vec![13]));
        assert_eq!(state.stats.forward_extra_pages_first_hit, 2);
    }

    #[test]
    fn eof_tail_needs_exact_size_and_a_live_ticket() {
        let cache = Mutex::new(ReadCache::new(4));
        let tail = b"tail";
        let base = WINDOW_UNIT;
        for (page, requested, size) in [
            (1, 4096, None), (1, 4096, Some(base + 3)), (1, 4096, Some(base + 5)),
            (0, 4096, Some(4)), (1, 8192, Some(base + 4)),
        ] {
            FillTicket::reserve(&cache, 1).unwrap().install_eof_tail(page, requested, size, tail);
        }
        let ticket = FillTicket::reserve(&cache, 1).unwrap();
        cache.lock().unwrap().invalidate(1);
        ticket.install_eof_tail(1, 4096, Some(base + 4), tail);
        assert_eq!(cache.lock().unwrap().used_bytes(), 0);
        FillTicket::reserve(&cache, 1).unwrap().install_eof_tail(1, 4096, Some(base + 4), tail);
        let mut state = cache.lock().unwrap();
        assert_eq!(state.used_bytes(), 4);
        assert_eq!(state.get_through_eof(1, base, 4096, 0).as_deref(), Some(&tail[..]));
        assert_eq!(state.get_through_eof(1, base + 1, 8, 0).as_deref(), Some(&tail[1..]));
        assert!(state.get_through_eof(1, base - 1, 8, 0).is_none());
        assert!(state.get_range(1, base, 4096, 0).is_none());
        assert!(state.get_through_eof(1, base, 4096, 1).is_none());
        state.invalidate(1);
        assert!(state.get_through_eof(1, base, 4096, 0).is_none());
    }

    #[test]
    fn eof_tail_pairs_in_either_order_and_respects_the_gap() {
        let full = [5; PAGE_BYTES];
        let tail = b"tail";
        for (page, tail_first) in [(0, true), (0, false), (2, true), (2, false)] {
            let cache = Mutex::new(ReadCache::new(4));
            let base = u64::from(page) * WINDOW_UNIT;
            let tail_base = 3 * WINDOW_UNIT;
            let install_page = || FillTicket::reserve(&cache, 1).unwrap().install(Some(page), &full);
            let install_tail = || FillTicket::reserve(&cache, 1).unwrap()
                .install_eof_tail(3, PAGE_BYTES as u32, Some(tail_base + 4), tail);
            if tail_first {
                install_tail();
                install_page();
            } else {
                install_page();
                install_tail();
            }
            let mut state = cache.lock().unwrap();
            let resident = state.sample().residency;
            assert_eq!((resident.windows, resident.window_bytes), (2, WINDOW_UNIT + 4));
            assert_eq!(resident.large_windows, 0);
            assert_eq!(state.get_through_eof(1, base, 4096, 0).as_deref(), Some(&full[..]));
            assert_eq!(state.get_through_eof(1, tail_base, 4096, 0).as_deref(), Some(&tail[..]));
            assert_eq!(state.get_through_eof(1, tail_base + 4, 4096, 0), Some(Vec::new()));
            let crossing = state.get_through_eof(1, base + WINDOW_UNIT - 1, 16, 0);
            assert_eq!(crossing, if page == 2 { Some(vec![5, b't', b'a', b'i', b'l']) } else { None });
            assert!(state.get_through_eof(1, tail_base, 4096, 1).is_none());
            assert!(state.get_range(1, tail_base, 4096, 0).is_none());
            state.invalidate(1);
            assert_eq!(state.used_bytes(), 0);
        }
    }

    #[test]
    fn adjacent_eof_refill_reuses_the_paid_page_only_in_the_same_generation() {
        for (page, len, generation, joined) in [
            (2, PAGE_BYTES, 7, true), (1, PAGE_BYTES, 7, false),
            (2, PAGE_BYTES / 2, 7, false), (2, PAGE_BYTES, 8, false),
        ] {
            let mut cache = ReadCache::new(1);
            cache.fill(1, Some(0), [5; PAGE_BYTES].as_slice(), 7);
            cache.fill_shape(1, FillShape::EofTail(3), b"tail", 7);
            assert_eq!(cache.used_bytes(), PAGE_BYTES + 4);
            cache.fill(1, Some(page), &vec![8; len], generation);
            assert_eq!(cache.used_bytes(), if joined { PAGE_BYTES + 4 } else { len });
            assert_eq!(cache.stats.fills, 3);
            assert!(cache.get_through_eof(1, 0, 1, 7).is_none());
            let crossing = cache.get_through_eof(1, 3 * WINDOW_UNIT - 1, 16, generation);
            assert_eq!(crossing, joined.then(|| vec![8, b't', b'a', b'i', b'l']));
            assert!(cache.get_through_eof(1, 3 * WINDOW_UNIT, 16, 8).is_none());
            cache.invalidate(1);
            assert_eq!(cache.used_bytes(), 0);
        }
    }

    #[test]
    fn eof_pair_refusal_preserves_the_resident_and_third_window_can_replace() {
        let full = [5; PAGE_BYTES];
        for tail_first in [false, true] {
            let cache = Mutex::new(ReadCache::with_byte_limit(4, PAGE_BYTES));
            let install_page = || FillTicket::reserve(&cache, 1).unwrap().install(Some(1), &full);
            let install_tail = || FillTicket::reserve(&cache, 1).unwrap()
                .install_eof_tail(2, 4096, Some(2 * WINDOW_UNIT + 4), b"tail");
            if tail_first {
                install_tail();
                install_page();
            } else {
                install_page();
                install_tail();
            }
            let mut state = cache.lock().unwrap();
            assert_eq!(state.used_bytes(), if tail_first { 4 } else { PAGE_BYTES });
            assert_eq!(state.stats.window_refused_fills, 1);
            assert_eq!(state.stats.evictions, 0);
            state.max_bytes += PAGE_BYTES;
            drop(state);
            if tail_first { install_page(); } else { install_tail(); }
            assert_eq!(cache.lock().unwrap().used_bytes(), PAGE_BYTES + 4);
            FillTicket::reserve(&cache, 1).unwrap().install(Some(0), &full);
            let mut state = cache.lock().unwrap();
            assert_eq!(state.used_bytes(), PAGE_BYTES);
            assert!(state.get_through_eof(1, 2 * WINDOW_UNIT, 4096, 0).is_none());
        }
    }

    #[test]
    fn revoked_fill_slot_cannot_be_reused_until_completion() {
        let cache = Mutex::new(ReadCache::new(4));
        let old = FillTicket::reserve(&cache, 1).unwrap();
        let unrelated = FillTicket::reserve(&cache, 2).unwrap();
        let mut tickets: Vec<_> = (0..FILL_TICKET_CAPACITY - 2)
            .map(|_| FillTicket::reserve(&cache, 1).unwrap())
            .collect();
        cache.lock().unwrap().invalidate(1);
        assert!(!old.is_live() && unrelated.is_live());
        assert!(FillTicket::reserve(&cache, 3).is_none());
        let full = cache.lock().unwrap().sample();
        assert_eq!(full.history.pending_fills, FILL_TICKET_CAPACITY as u64);
        assert_eq!(full.activity.fill_tickets_full, 1);
        assert_eq!(full.activity.fill_tickets_revoked, (FILL_TICKET_CAPACITY - 1) as u64);
        old.install(None, b"old!");
        assert_eq!(cache.lock().unwrap().used_bytes(), 0);
        FillTicket::reserve(&cache, 1).unwrap().install(None, b"new!");
        unrelated.install(None, b"live");
        let live = FillTicket::reserve(&cache, 3).unwrap();
        let mut state = cache.lock().unwrap();
        assert_eq!(state.get(1), Some(&b"new!"[..]));
        assert_eq!(state.get(2), Some(&b"live"[..]));
        state.clear();
        drop(state);
        live.install(None, b"late after rollback");
        tickets.pop().unwrap().install(None, b"old!");
        drop(tickets);
        let state = cache.lock().unwrap();
        assert_eq!(state.used_bytes(), 0);
        assert_eq!(state.sample().history.pending_fills, 0);
        assert_eq!(state.sample().activity.fill_tickets_revoked, FILL_TICKET_CAPACITY as u64);
    }

    #[test]
    fn clearing_and_invalidating_the_last_entry_release_tables() {
        let governor = Governor::mounted_read_cache();
        let dataset = [1; 16].into();
        let mut cache = ReadCache::new(8);
        cache.set_budget(governor.clone(), dataset);
        for ino in 1..=8 {
            cache.insert(ino, b"payload", 1);
        }
        assert_eq!(governor.partition_used(dataset, BudgetCategory::DataCache), (56 + cache.table_bytes()) as u64);
        for ino in 1..8 {
            cache.invalidate(ino);
        }
        assert_eq!(cache.get(8), Some(&b"payload"[..]));
        cache.invalidate(8);
        cache.invalidate(8);
        assert_eq!(cache.table_capacities(), (0, 0));
        assert_eq!(governor.partition_used(dataset, BudgetCategory::DataCache), 0);
        assert_eq!((cache.stats.invalidations, cache.stats.invalidated_bytes), (8, 56));
        cache.insert(8, b"updated", 2);
        cache.insert(9, b"extra", 2);
        cache.clear();
        cache.clear();
        assert_eq!(cache.table_capacities(), (0, 0));
        assert_eq!(governor.partition_used(dataset, BudgetCategory::DataCache), 0);
        assert_eq!((cache.stats.invalidations, cache.stats.invalidated_bytes), (10, 68));
        assert_eq!(cache.stats.evicted_bytes, 0);
        let saturated = cache.stats.plus(ReadCacheStats { invalidated_bytes: u64::MAX - 67, ..Default::default() });
        assert_eq!(saturated.invalidated_bytes, u64::MAX);
    }

    impl RefusalHistory {
        fn repeat(&mut self, key: RefusedFill) -> bool {
            self.record(key, &mut 0)
        }
    }

    #[test]
    fn refusal_losses_count_only_live_members_displaced_for_space() {
        let mut history = RefusalHistory::default();
        let mut losses = 0;
        let file = |ino, bytes| RefusedFill { ino, generation: 1, bytes, window: None };
        // Use pages beyond the compact range so each new page needs a slot.
        let window = |ino, page: u32| RefusedFill { window: Some(256 + page), ..file(ino, 4096) };
        for key in [file(1, 512), file(2, 1024), file(3, 1536), file(32, 4096), file(33, 4096),
                    window(64, 0), window(65, 0), window(66, 0), window(67, 1)] {
            assert!(!history.record(key, &mut losses));
        }
        history.forget(1);
        assert!(history.record(window(67, 1), &mut losses));
        assert!(!history.record(window(67, 2), &mut losses));
        assert_eq!(losses, 0);
        assert!(!history.record(window(68, 3), &mut losses));
        assert_eq!(losses, 2); // Two remaining lengths.
        assert!(!history.record(window(69, 4), &mut losses));
        assert_eq!(losses, 4); // Two whole files.
        // Changing a member of the oldest group cancels that member.
        // Only the two other windows are displaced by the new group.
        assert!(!history.record(window(65, 5), &mut losses));
        assert_eq!(losses, 6);
        history.after_fill(67, FillFunding::Sibling);
        assert!(!history.record(window(70, 6), &mut losses));
        history.after_fill(68, FillFunding::Local);
        assert!(!history.record(window(71, 7), &mut losses));
        assert_eq!(losses, 6);
    }

    #[test]
    fn refusals_follow_the_latest_range_of_each_inode() {
        let mut history = RefusalHistory::default();
        let key = RefusedFill { ino: 1, generation: 1, window: None, bytes: 4096 };
        for ino in [1, 33, 65, 97] {
            assert!(!history.repeat(RefusedFill { ino, ..key }));
        }
        assert!(history.repeat(key));
        assert!(!history.repeat(RefusedFill { ino: 129, ..key }));
        assert!(!history.repeat(RefusedFill { ino: 33, ..key }));
        assert!(history.repeat(key));
        for other in [
            RefusedFill { generation: 2, ..key },
            RefusedFill { bytes: 1024, ..key },
            RefusedFill { window: Some(0), ..key },
            RefusedFill { window: Some(2), ..key },
        ] {
            assert!(!history.repeat(other));
            assert!(!history.repeat(key));
        }
    }

    #[test]
    fn whole_file_refusals_share_exact_membership_without_growing_the_history() {
        let mut history = RefusalHistory::default();
        assert!(size_of::<RefusalHistory>() <= 128);
        let file = |ino| RefusedFill { ino, generation: u64::MAX, window: None, bytes: 65536 };
        for ino in (0..96).chain(u64::MAX - 31..=u64::MAX) {
            assert!(!history.repeat(file(ino)));
        }
        for ino in (0..96).chain(u64::MAX - 31..=u64::MAX) {
            assert!(history.repeat(file(ino)));
        }
        history.forget(31);
        assert!(history.repeat(file(30)));
        assert!(!history.repeat(file(31)));
        assert!(history.repeat(file(32)));
        assert!(!history.repeat(file(96)));
        assert!(!history.repeat(file(64)));
        assert!(history.repeat(file(32)));
    }

    #[test]
    fn refused_offsets_preserve_each_page_through_grants_and_invalidation() {
        let mut cache = ReadCache::new(1);
        let key = |ino| RefusedFill { ino, generation: 7, window: Some(255 - ino as u32), bytes: 94208 };
        for ino in 0..11 {
            assert!(!cache.denied.repeat(key(ino)));
        }
        let full = cache.sample().history;
        assert_eq!((full.refused_windows, full.refusal_groups), (11, 1));
        for ino in 0..11 {
            assert!(cache.denied.repeat(key(ino)));
        }
        cache.invalidate(0);
        cache.denied.after_fill(10, FillFunding::Sibling);
        assert_eq!(cache.sample().history, ReadCacheHistory { refused_windows: 9, ..full });
        assert!(!cache.denied.repeat(key(10)));
        assert!(!cache.denied.repeat(key(0)));
        for changed in [
            RefusedFill { window: key(2).window, ..key(1) },
            RefusedFill { window: Some(0), ..key(1) },
            RefusedFill { window: Some(256), ..key(1) },
            RefusedFill { window: None, ..key(1) },
            RefusedFill { bytes: 94207, ..key(1) },
            RefusedFill { generation: 8, ..key(1) },
        ] {
            assert!(!cache.denied.repeat(changed));
            assert!(cache.denied.repeat(changed));
            assert!(cache.denied.repeat(key(2)));
            assert!(!cache.denied.repeat(key(1)));
            assert_eq!(cache.sample().history, full);
        }
        for ino in 0..11 {
            cache.invalidate(ino);
        }
        assert_eq!(cache.sample().history.refusal_groups, 0);
    }

    #[test]
    fn refused_offsets_respect_block_edges_and_count_displaced_cells() {
        let key = |ino, page| RefusedFill { ino, generation: 1, window: Some(page), bytes: 4096 };
        let mut history = RefusalHistory::default();
        let mut lost = 0;
        for request in [key(10, 1), key(0, 255), key(11, 2), key(12, 0), key(13, 256)] {
            assert!(!history.record(request, &mut lost));
        }
        assert_eq!(lost, 0);
        assert!(!history.record(key(14, u32::MAX), &mut lost));
        assert_eq!(lost, 2);
        assert!(history.repeat(key(11, 2)));
        assert!(history.repeat(key(12, 0)));
        assert!(history.repeat(key(13, 256)));
        assert!(!history.repeat(key(10, 1)));
    }

    #[test]
    fn refused_windows_share_only_exact_requests_and_keep_independent_counts() {
        let mut cache = ReadCache::new(1);
        let window = |ino| RefusedFill { ino, generation: 1, window: Some(0), bytes: 81920 };
        for ino in (0..32).chain(u64::MAX - 31..=u64::MAX) {
            assert!(!cache.denied.repeat(window(ino)));
        }
        let history = cache.sample().history;
        assert_eq!((history.refused_windows, history.refused_files, history.refusal_groups), (64, 0, 2));
        assert!(cache.denied.repeat(window(0)));
        cache.denied.after_fill(0, FillFunding::Sibling);
        cache.invalidate(u64::MAX);
        assert_eq!(cache.sample().history, ReadCacheHistory { refused_windows: 62, ..history });
        assert!(!cache.denied.repeat(window(0)));
        assert!(!cache.denied.repeat(window(u64::MAX)));
        for changed in [
            RefusedFill { generation: 2, ..window(1) },
            RefusedFill { bytes: u32::MAX as usize, ..window(1) },
            RefusedFill { window: Some(u32::MAX), ..window(1) },
            RefusedFill { window: None, ..window(1) },
        ] {
            assert!(!cache.denied.repeat(changed));
            assert!(cache.denied.repeat(changed));
            assert!(cache.denied.repeat(window(31)));
            assert!(!cache.denied.repeat(window(1)));
            assert_eq!(cache.sample().history, history);
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn oversized_window_cannot_leave_truncated_refusal_evidence() {
        let mut history = RefusalHistory::default();
        let small = RefusedFill { ino: 1, generation: 1, window: Some(9), bytes: 4096 };
        let large = RefusedFill { bytes: (1usize << 32) + small.bytes, ..small };
        for ino in [1, 33, 65, 97] {
            assert!(!history.repeat(RefusedFill { ino, ..small }));
        }
        assert!(!history.repeat(RefusedFill { ino: 129, ..large }));
        assert!(history.repeat(small));
        assert!(!history.repeat(large));
        assert!(!history.repeat(large));
        assert!(!history.repeat(small));
    }

    #[test]
    fn mixed_refusals_preserve_exact_lengths_through_grants_and_invalidation() {
        let mut history = RefusalHistory::default();
        let file = |ino| RefusedFill {
            ino, generation: 1, window: None, bytes: (ino as usize + 1) * SIZE_UNIT,
        };
        for ino in 0..15 {
            assert!(!history.repeat(file(ino)));
        }
        assert!(history.0[1].is_none());
        assert!(!history.repeat(file(15)));
        history.forget(4);
        assert!(history.repeat(file(14)));
        history.after_fill(14, FillFunding::Sibling);
        assert_eq!(history.find(15), Some((1, file(15))));
        for ino in 0..15 {
            if matches!(ino, 4 | 14) {
                assert!(history.find(ino).is_none());
            } else {
                assert_eq!(history.find(ino), Some((0, file(ino))));
            }
        }
        for changed in [
            RefusedFill { bytes: file(1).bytes, ..file(0) },
            RefusedFill { generation: 2, ..file(0) },
            RefusedFill { window: Some(0), ..file(0) },
        ] {
            assert!(!history.repeat(changed));
            assert!(!history.repeat(file(0)));
            assert!(history.repeat(file(1)));
        }
    }

    #[test]
    fn mixed_refusals_never_round_or_break_up_a_shared_bitmap() {
        let mut history = RefusalHistory::default();
        let file = |ino, bytes| RefusedFill { ino, generation: 1, window: None, bytes };
        for bytes in [0, 511, 513, 256 * SIZE_UNIT, usize::MAX] {
            history.clear();
            assert!(!history.repeat(file(0, bytes)));
            assert!(!history.repeat(file(1, SIZE_UNIT)));
            assert!(history.0[1].is_some());
            assert!(history.repeat(file(0, bytes)));
            assert!(!history.repeat(file(0, SIZE_UNIT)));
        }
        history.clear();
        for ino in [1, 2, 31] {
            assert!(!history.repeat(file(ino, SIZE_UNIT)));
        }
        assert!(!history.repeat(file(3, 255 * SIZE_UNIT)));
        assert!(!history.repeat(file(4, 2 * SIZE_UNIT)));
        assert_eq!(history.find(3), Some((0, file(3, 255 * SIZE_UNIT))));
        for ino in [1, 2, 31] {
            assert_eq!(history.find(ino), Some((1, file(ino, SIZE_UNIT))));
        }
        history.forget(3);
        history.forget(4);
        assert_eq!(history.find(31), Some((0, file(31, SIZE_UNIT))));
    }

    #[test]
    fn changing_a_member_replaces_only_its_own_refusal() {
        let mut history = RefusalHistory::default();
        let a = RefusedFill { ino: 0, generation: 1, window: None, bytes: 4096 };
        let b = RefusedFill { ino: 31, ..a };
        assert!(!history.repeat(a));
        assert!(!history.repeat(b));
        for changed in [
            RefusedFill { window: Some(0), ..a },
            RefusedFill { window: Some(u32::MAX), ..a },
            RefusedFill { generation: 2, ..a },
            RefusedFill { bytes: 8192, ..a },
        ] {
            assert!(!history.repeat(changed));
            assert!(history.repeat(b));
            assert!(history.repeat(changed));
            assert!(!history.repeat(a));
            assert!(history.repeat(b));
        }
    }

    #[test]
    fn sibling_grants_consume_only_the_funded_inode_across_groups() {
        let mut history = RefusalHistory::default();
        let file = |ino| RefusedFill { ino, generation: 1, window: None, bytes: 4096 };
        let header = RefusedFill { window: Some(0), ..file(5) };
        let middle = RefusedFill { window: Some(8), ..file(6) };
        for key in [file(1), file(2), file(31), file(32), header, middle] {
            assert!(!history.repeat(key));
        }
        for key in [file(1), header, file(32), middle, file(2), file(31)] {
            assert!(history.repeat(key));
            history.after_fill(key.ino, FillFunding::Sibling);
            assert_eq!(history.find(key.ino), None);
        }
        assert!(history.0.iter().all(Option::is_none));
    }

    #[test]
    fn refusal_gauges_count_live_members_without_consuming_them() {
        let mut cache = ReadCache::new(1);
        let empty = cache.sample().history;
        let file = |ino, bytes| RefusedFill { ino, generation: 1, bytes, window: None };
        let header = RefusedFill { window: Some(0), ..file(90, 4096) };
        for key in [file(1, 512), file(2, 1024), file(32, 4096), file(63, 4096), header] {
            assert!(!cache.denied.repeat(key));
        }
        let full = ReadCacheHistory {
            refused_files: 4, refused_windows: 1, refusal_groups: 3, ..empty
        };
        assert_eq!(cache.sample().history, full);
        assert!(cache.denied.repeat(header));
        assert_eq!(cache.sample().history, full);
        cache.invalidate(2);
        assert_eq!(cache.sample().history, ReadCacheHistory { refused_files: 3, ..full });
        assert!(cache.denied.repeat(file(32, 4096)));
        cache.denied.after_fill(32, FillFunding::Sibling);
        assert_eq!(cache.sample().history, ReadCacheHistory {
            refused_files: 2, ..full
        });
        cache.clear();
        assert_eq!(cache.sample().history, empty);
    }

    #[test]
    fn local_fill_or_clear_forgets_all_pressure_hints() {
        let mut cache = ReadCache::new(1);
        let a = RefusedFill { ino: 1, generation: 3, window: Some(2), bytes: 4096 };
        let b = RefusedFill { ino: 2, ..a };
        assert!(!cache.denied.repeat(a));
        assert!(!cache.denied.repeat(b));
        cache.invalidate(a.ino);
        assert!(cache.denied.repeat(b));
        assert!(!cache.denied.repeat(a));
        cache.insert(3, b"accepted", 3);
        assert!(!cache.denied.repeat(a));
        assert!(!cache.denied.repeat(b));
        cache.clear();
        assert!(!cache.denied.repeat(a));
        assert!(!cache.denied.repeat(b));
    }

    #[test]
    fn sibling_refill_needs_payload_before_touching_donor() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Donor {
            cache: Arc<Mutex<ReadCache>>,
            probes: Arc<AtomicUsize>,
        }
        impl PoolVictims for Donor {
            fn try_fund(&mut self, request: FundingRequest) -> bool {
                self.probes.fetch_add(1, Ordering::Relaxed);
                self.cache.lock().unwrap().donate(request)
            }
        }

        for shape in [FillShape::Complete, FillShape::Window(2)] {
            let governor = Governor::mounted_read_cache();
            let donor = [1; 16].into();
            let receiver = [2; 16].into();
            let category = BudgetCategory::DataCache;
            let mut source = ReadCache::new(2);
            let mut target = ReadCache::new(2);
            assert!(source.set_budget(governor.clone(), donor));
            assert!(target.set_budget(governor.clone(), receiver));
            let payload = [0x42; PAGE_BYTES];
            source.insert(10, &[0x15; PAGE_BYTES], 1);
            let extra = target.prepare_tables(20).unwrap().bytes;
            source.insert(11, &vec![0x27; PAGE_BYTES + extra], 1);
            let source_charge = governor.partition_used(donor, category);
            let home = governor.partition_limit(receiver, category);
            // Place the rest of the Pool budget outside the victim registry.
            governor.admit_for_partition([3; 16].into(), category, home).unwrap();
            governor.admit_for_partition([4; 16].into(), category, home - source_charge).unwrap();
            let total = governor.total_used();

            let source = Arc::new(Mutex::new(source));
            let probes = Arc::new(AtomicUsize::new(0));
            let pool: Arc<Mutex<dyn PoolVictims + Send>> = Arc::new(Mutex::new(Donor {
                cache: Arc::clone(&source), probes: Arc::clone(&probes),
            }));
            target.set_pressure(Arc::downgrade(&pool));
            assert!(target.try_insert(20, shape, &payload, 1, |_| panic!("first refusal must not allocate")).is_none());
            let mut attempted = false;
            assert!(target.try_insert(20, shape, &payload, 1, |_| { attempted = true; None }).is_none());
            assert!(attempted);
            assert_eq!(probes.load(Ordering::Relaxed), 0);
            assert_eq!(target.stats.pressure_deferrals, 1);
            assert_eq!(target.stats.pressure_retry_failures, 1);
            assert_eq!(target.stats.sibling_grants, 0);
            assert_eq!(governor.total_used(), total);
            assert_eq!(governor.partition_used(donor, category), source_charge);
            assert_eq!(governor.partition_used(receiver, category), 0);
            {
                let mut source = source.lock().unwrap();
                assert_eq!(source.stats.sibling_evictions, 0);
                assert_eq!(source.order, [10, 11]);
                assert_eq!(source.get(10), Some(&[0x15; PAGE_BYTES][..]));
                // Restore the test's cold victim without touching its order.
                source.data.get_mut(&10).unwrap().chances = 0;
            }

            // Give the donor a payload large enough to pay for the receiver's
            // payload and initial tables without changing the Pool total.
            {
                let mut source = source.lock().unwrap();
                let extra = target.prepare_tables(20).unwrap().bytes;
                governor.release_for_partition([4; 16].into(), category, extra as u64);
                source.insert(10, &vec![0x15; PAGE_BYTES + extra], 1);
            }
            target.fill_shape(20, shape, &payload, 1);
            assert_eq!(probes.load(Ordering::Relaxed), 1);
            assert_eq!(target.stats.sibling_grants, 1);
            assert_eq!(target.stats.fills, 1);
            assert_eq!(source.lock().unwrap().stats.sibling_evictions, 1);
            assert_eq!(governor.total_used(), total);
            let offset = u64::from(shape.page().unwrap_or(0)) * WINDOW_UNIT;
            assert_eq!(target.get_through_eof(20, offset, PAGE_BYTES as u32, 1), Some(payload.to_vec()));
            assert_eq!(governor.partition_used(receiver, category), (target.used_bytes() + target.table_bytes()) as u64);
        }
    }

    #[test]
    fn denied_growth_keeps_victims_and_reuses_their_charge_on_refill() {
        let governor = Governor::mounted_read_cache();
        let dataset = [1; 16].into();
        let home = governor.partition_limit(dataset, BudgetCategory::DataCache);
        let mut cache = ReadCache::new(3);
        assert!(cache.set_budget(governor.clone(), dataset));
        cache.insert(1, b"1", 1);
        cache.insert(2, b"22", 1);
        cache.insert(3, b"333", 1);
        assert!(cache.get(1).is_some());
        assert!(cache.get(3).is_some());
        governor.admit_for_partition([2; 16].into(), BudgetCategory::DataCache, home).unwrap();
        let resident = 6 + cache.table_bytes() as u64;
        governor.admit_for_partition([3; 16].into(), BudgetCategory::DataCache, home - resident).unwrap();

        cache.insert(4, b"4444", 2);
        assert_eq!((cache.stats.refused_fills, cache.stats.scan_bypasses), (1, 0));
        assert_eq!(cache.stats.scan_bypassed_fill_bytes, 0);
        assert_eq!((cache.stats.pressure_deferrals, cache.stats.pressure_retry_failures), (1, 0));
        // No mount inventory: a qualified retry cannot move credit.
        cache.insert(4, b"4444", 2);
        assert_eq!((cache.stats.pressure_deferrals, cache.stats.pressure_retry_failures), (1, 1));
        assert_eq!((cache.stats.sibling_grants, cache.stats.sibling_grant_bytes), (0, 0));
        assert_eq!(cache.stats.refused_fills, 2);
        assert_eq!(cache.order, [1, 2, 3]);
        assert_eq!(cache.data[&1].chances, 1);
        assert_eq!(cache.data[&2].chances, 0);
        assert_eq!(cache.data[&3].chances, 1);
        assert!(!cache.data.contains_key(&4));
        assert_eq!(cache.used_bytes(), 6);
        assert_eq!(governor.total_used(), 2 * home);

        // An equal-size replacement needs only its local victim's bytes.
        cache.insert(5, b"55", 2);
        assert_eq!(cache.order, [3, 1, 5]);
        assert!(!cache.data.contains_key(&2));
        assert_eq!(governor.total_used(), 2 * home);
        governor.release_for_partition([3; 16].into(), BudgetCategory::DataCache, 3);
        cache.insert(4, b"4444", 2);
        assert!(!cache.data.contains_key(&1));
        assert_eq!(governor.total_used(), 2 * home);
    }

    #[test]
    fn shared_budget_releases_evictions_invalidation_and_last_mount_handle() {
        use tidefs_cache_core::GovernorConfig;
        let sample = ReadCache::new(1);
        let weight = 6 + sample.prepare_tables(1).unwrap().bytes as u64;
        let budget = Governor::new(GovernorConfig {
            total_budget_bytes: 2 * weight,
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
            let mut r = ReadCache::new(1);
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
        assert_eq!(budget.total_used(), 2 * weight);
        drop(a);
        assert_eq!(budget.total_used(), weight);
        c.insert(2, b"cccccc", 4);
        assert_eq!(c.get_range(2, 0, 6, 4), Some(b"cccccc".to_vec()));
        c.invalidate(2);
        assert_eq!(budget.total_used(), weight);
        assert_eq!(b.get_range(2, 0, 6, 4), Some(b"bbbbbb".to_vec()));
        b.clear();
        assert_eq!(budget.total_used(), 0);
    }

    #[test]
    fn table_growth_is_refused_before_replacing_the_working_set() {
        let governor = Governor::mounted_read_cache();
        let dataset = [1; 16].into();
        let category = BudgetCategory::DataCache;
        let limit = governor.partition_limit(dataset, category);
        let mut cache = ReadCache::new(8);
        cache.set_budget(governor.clone(), dataset);
        cache.insert(1, b"a", 1);
        let used = (1 + cache.table_bytes()) as u64;
        governor.admit_for_partition(dataset, category, limit - used - 1).unwrap();
        cache.insert(2, b"b", 1);
        assert_eq!(cache.get(1), Some(&b"a"[..]));
        assert!(cache.get(2).is_none());
        assert_eq!(governor.partition_used(dataset, category), limit - 1);
        governor.release_for_partition(dataset, category, limit - used - 1);
        cache.insert(2, b"b", 1);
        assert_eq!(cache.get(2), Some(&b"b"[..]));
        assert_eq!(governor.partition_used(dataset, category), (2 + cache.table_bytes()) as u64);
    }

    #[test]
    fn window_needs_coverage_and_a_current_whole_inode_fence() {
        let mut cache = ReadCache::new(4);
        let base = u64::from(u32::MAX) * WINDOW_UNIT;
        for offset in [1, base + 1, base + WINDOW_UNIT, u64::MAX] {
            assert_eq!(cache.repeated_window(1, offset, 5, 3), None);
            assert_eq!(cache.repeated_window(1, offset, 5, 3), None);
        }
        assert_eq!(cache.repeated_window(1, base, 5, 3), None);
        assert_eq!(cache.repeated_window(1, base, 5, 4), None);
        let window = cache.repeated_window(1, base, 5, 4);
        assert_eq!(window, Some(u32::MAX));
        cache.fill(1, window, b"slice", 4);
        assert_eq!(cache.get(1), None);
        assert_eq!(cache.get_range(1, base, 5, 4), None);
        assert_eq!(cache.get_through_eof(1, base + 1, 3, 4), Some(b"lic".to_vec()));
        for (start, size) in [(0, 5), (base - 1, 2), (base + 4, 2), (base + 5, 1), (u64::MAX, 2)] {
            assert_eq!(cache.get_through_eof(1, start, size, 4), None);
        }
        assert_eq!(cache.get_through_eof(1, base, 5, 5), None);
        cache.invalidate(1);
        assert_eq!(cache.repeated_window(1, base, 5, 4), None);
        assert_eq!(cache.used_bytes(), 0);
        cache.clear();
        assert_eq!(cache.repeated_window(1, base, 5, 4), None);
    }

    #[test]
    fn alternating_ranges_are_one_entry_and_never_serve_the_gap() {
        for header_first in [true, false] {
            let mut cache = ReadCache::with_byte_limit(1, 8);
            let mut parts = [(0, b"head"), (9, b"body")];
            if !header_first { parts.reverse(); }
            for (page, data) in parts {
                cache.fill(1, Some(page), data, 3);
            }
            let base = 9 * WINDOW_UNIT;
            assert_eq!(cache.order, [1]);
            assert_eq!(cache.used_bytes(), 8);
            assert_eq!(cache.sample().residency.windows, 2);
            assert_eq!(cache.get_through_eof(1, 0, 4, 3), Some(b"head".to_vec()));
            assert_eq!(cache.get_through_eof(1, base + 1, 3, 3), Some(b"ody".to_vec()));
            for start in [1, 4, base - 1, base + 1] {
                assert_eq!(cache.get_through_eof(1, start, 4, 3), None);
            }
            assert_eq!(cache.get_through_eof(1, base, 4, 4), None);
            assert_eq!(cache.get_range(1, base, 4, 3), None);
            cache.invalidate(1);
            assert_eq!(cache.used_bytes(), 0);
            assert_eq!(cache.sample().residency.windows, 0);
        }
    }

    #[test]
    fn adjacent_pair_slides_without_growing_or_claiming_eof() {
        let body: Vec<u8> = (0..6).flat_map(|byte| [byte; PAGE_BYTES]).collect();
        let window = |page: usize| &body[page * PAGE_BYTES..(page + 2) * PAGE_BYTES];
        for (incoming, preferred, first) in [(0, 1_u32, 0), (4, 3, 2)] {
            let mut cache = ReadCache::with_byte_limit(1, 4 * PAGE_BYTES);
            cache.fill(1, Some(1), window(1), 7);
            cache.fill(1, Some(3), window(3), 7);
            assert_eq!(cache.get_through_eof(1, u64::from(preferred) * WINDOW_UNIT, 8192, 7)
                .as_deref(), Some(window(preferred as usize)));
            cache.fill(1, Some(incoming), window(incoming as usize), 7);
            assert_eq!(cache.used_bytes(), 4 * PAGE_BYTES);
            assert_eq!(cache.order, [1]);
            let base = first * PAGE_BYTES;
            assert_eq!(cache.get_through_eof(1, base as u64, 16384, 7).as_deref(),
                       Some(&body[base..base + 4 * PAGE_BYTES]));
            assert!(cache.get_through_eof(1, base as u64, 16385, 7).is_none());
            assert!(cache.get_through_eof(1, base as u64, 4096, 8).is_none());
        }
    }

    #[test]
    fn shifted_pair_trim_keeps_the_preferred_range_and_charges_actual_bytes() {
        let body: Vec<u8> = (0..6).flat_map(|byte| [byte; PAGE_BYTES]).collect();
        let window = |page: usize| &body[page * PAGE_BYTES..(page + 2) * PAGE_BYTES];
        let entrant = [0xff; 3 * PAGE_BYTES];
        for (incoming, preferred) in [(0, 1_u32), (4, 3)] {
            for pages in [1, 2] {
                let governor = Governor::mounted_read_cache();
                let key = [1; 16].into();
                let mut cache = ReadCache::new(4);
                assert!(cache.set_budget(governor.clone(), key));
                cache.fill(1, Some(1), window(1), 7);
                cache.fill(1, Some(3), window(3), 7);
                let offset = u64::from(preferred) * WINDOW_UNIT;
                assert!(cache.get_through_eof(1, offset, 8192, 7).is_some());
                cache.fill(1, Some(incoming), window(incoming as usize), 7);
                assert_eq!(cache.shifted_pair, Some(1));
                let saved = pages * PAGE_BYTES;
                let future = cache.prepare_tables(2).unwrap().bytes;
                cache.max_bytes = future + cache.used_bytes() + entrant.len() - saved;
                cache.fill(2, None, &entrant, 8);
                assert_eq!(cache.order, [1, 2]);
                assert_eq!(cache.shifted_pair, None);
                assert_eq!(cache.stats.evictions, 0);
                assert_eq!(cache.stats.window_trim_bytes, saved as u64);
                assert_eq!(governor.total_used(), cache.max_bytes as u64);
                assert!(cache.get_through_eof(1, offset, 8192, 8).is_none());
                assert_eq!(cache.get_through_eof(1, offset, 8192, 7).as_deref(), Some(window(preferred as usize)));
                assert_eq!(cache.get_through_eof(1, u64::from(incoming) * WINDOW_UNIT, 8192, 7).as_deref(),
                           (pages == 1).then_some(window(incoming as usize)));
                cache.invalidate(1);
                assert!(cache.get_through_eof(1, offset, 8192, 7).is_none());
                cache.clear();
                assert_eq!(governor.total_used(), 0);
            }
        }
    }

    #[test]
    fn shifted_pair_unchanged_when_trim_growth_is_refused() {
        let governor = Governor::mounted_read_cache();
        let key = [1; 16].into();
        let mut cache = ReadCache::new(4);
        assert!(cache.set_budget(governor.clone(), key));
        for page in [1, 3, 4] {
            cache.fill(1, Some(page), &[page as u8; 2 * PAGE_BYTES], 7);
        }
        let old = cache.data[&1].bytes.clone();
        let mut tables = cache.prepare_tables(2);
        let current = cache.current_bytes;
        let before = cache.table_bytes();
        let remainder = governor.partition_limit(key, BudgetCategory::DataCache) - governor.total_used();
        governor.admit_for_partition(key, BudgetCategory::DataCache, remainder).unwrap();
        assert!(cache.admit_by_trimming_shift(2, &[8; 3 * PAGE_BYTES], 7, current - PAGE_BYTES, before, &mut tables).is_none());
        assert_eq!(cache.shifted_pair, Some(1));
        assert_eq!(cache.order, [1]);
        assert_eq!(cache.current_bytes, current);
        assert_eq!(cache.data[&1].bytes, old);
        assert_eq!(cache.stats.window_trims, 0);
        governor.release_for_partition(key, BudgetCategory::DataCache, remainder);
        assert!(cache.get_through_eof(1, 3 * WINDOW_UNIT, 8192, 7).is_some());
        assert_eq!(cache.shifted_pair, None);
    }

    #[test]
    fn interior_pair_preserves_offsets_at_the_distance_limit() {
        let high = u32::MAX;
        let low = high - u32::from(u16::MAX);
        let first = u64::from(low) * WINDOW_UNIT;
        let second = u64::from(high) * WINDOW_UNIT;
        for reverse in [false, true] {
            let mut cache = ReadCache::with_byte_limit(1, 8);
            let mut parts = [(first, b"left"), (second, b"last")];
            if reverse { parts.reverse(); }
            for (offset, _) in parts {
                assert_eq!(cache.repeated_window(1, offset, 4, 9), None);
            }
            for (offset, data) in parts {
                let page = cache.repeated_window(1, offset, 4, 9).unwrap();
                cache.fill(1, Some(page), data, 9);
            }
            assert_eq!(cache.order, [1]);
            assert_eq!(cache.sample().residency.windows, 2);
            assert_eq!(cache.get_through_eof(1, first, 4, 9), Some(b"left".to_vec()));
            assert_eq!(cache.get_through_eof(1, second, 4, 9), Some(b"last".to_vec()));
            for start in [0, first - 1, first + 1, first + 4, second - 1, second + 1] {
                assert_eq!(cache.get_through_eof(1, start, 4, 9), None);
            }
            assert_eq!(cache.get_through_eof(1, first, 4, 10), None);
        }
        assert_eq!(pair_distance(low - 1, high, 4), None);
        assert_eq!(pair_distance(1, 2, WINDOW_UNIT + 1), None);
        assert_eq!(pair_distance(1, 2, WINDOW_UNIT), Some(1));
        assert_eq!(pair_distance(0, high, 4), Some(0));
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<ReadCacheEntry>(), 32);
    }

    #[test]
    fn adjacent_windows_cover_one_read_but_do_not_prove_eof() {
        let len = WINDOW_UNIT as usize;
        let data = [vec![11; len], vec![22; len]].concat();
        for page in [0_u32, 7, u32::MAX - 1] {
            let start = u64::from(page) * WINDOW_UNIT;
            let mut cache = ReadCache::with_byte_limit(1, data.len());
            cache.fill(1, Some(page + 1), &data[len..], 4);
            cache.fill(1, Some(page), &data[..len], 4);
            let crossing = start + WINDOW_UNIT - 2;
            assert_eq!(cache.get_through_eof(1, crossing, 4, 4), Some(vec![11, 11, 22, 22]));
            assert_eq!(cache.stats.window_hits, 1);
            assert_eq!(cache.stats.window_hit_bytes, 4);
            assert_eq!(cache.get_through_eof(1, start, data.len() as u32, 4), Some(data.clone()));
            assert_eq!(cache.get_through_eof(1, start, data.len() as u32 + 1, 4), None);
            assert_eq!(cache.get_range(1, crossing, 4, 4), None);
            assert_eq!(cache.get_through_eof(1, crossing, 4, 5), None);
            assert_eq!(cache.sample().residency.windows, 2);
        }
        // A one-byte hole is enough to prevent joining the allocations.
        let mut cache = ReadCache::new(1);
        cache.fill(1, Some(0), &data[..len - 1], 4);
        cache.fill(1, Some(1), &data[len + 1..], 4);
        assert_eq!(cache.get_through_eof(1, WINDOW_UNIT - 2, 4, 4), None);
    }

    fn interior_cycle(pages: [u32; 3], limit: usize) -> ReadCache {
        let mut cache = ReadCache::with_byte_limit(1, limit);
        for page in pages {
            assert_eq!(cache.repeated_window(1, u64::from(page) * WINDOW_UNIT, 4096, 9), None);
        }
        assert_eq!(cache.used_bytes(), 0);
        for page in pages {
            let repeat = cache.repeated_window(1, u64::from(page) * WINDOW_UNIT, 4096, 9);
            assert_eq!(repeat, Some(page));
            cache.fill(1, repeat, &[page as u8; 4096], 9);
        }
        cache
    }

    #[test]
    fn packed_prefix_never_proves_eof_or_serves_a_gap() {
        for pages in [[0, 1, 2], [1, 0, 2], [1, 2, 0]] {
            let mut cache = interior_cycle(pages, 4 * PAGE_BYTES + BITMAP_BYTES);
            let prefix: Vec<_> = (0..3).flat_map(|p| [p; PAGE_BYTES]).collect();
            assert_eq!(cache.get_through_eof(1, 0, 12288, 9), Some(prefix.clone()));
            assert_eq!(cache.get_through_eof(1, 0, 12289, 9), None);
            assert_eq!(cache.repeated_window(1, 4 * WINDOW_UNIT, 4096, 9), None);
            assert_eq!(cache.repeated_window(1, 5 * WINDOW_UNIT, 4096, 9), None);
            assert_eq!(cache.repeated_window(1, 6 * WINDOW_UNIT, 4096, 9), None);
            let repeat = cache.repeated_window(1, 4 * WINDOW_UNIT, 4096, 9);
            assert_eq!(repeat, Some(4));
            cache.fill(1, repeat, &[4; PAGE_BYTES], 9);
            assert_eq!(cache.sample().residency.cluster_windows, 4);
            assert_eq!(cache.get_through_eof(1, 0, 12288, 9), Some(prefix));
            assert_eq!(cache.get_through_eof(1, 0, 12289, 9), None);
            assert_eq!(cache.get_through_eof(1, 0, 1, 10), None);
            assert!(cache.get(1).is_none());
            assert_eq!(cache.stats.window_history_misses, 0);
        }
    }

    #[test]
    fn displaced_header_returns_without_matching_unused_history() {
        let mut cache = interior_cycle([1, 2, 3], 3 * PAGE_BYTES);
        for p in [1, 2] {
            assert!(cache.get_through_eof(1, p * WINDOW_UNIT, 1, 9).is_some());
        }
        assert_eq!(cache.repeated_window(1, 0, 4096, 9), None);
        assert_eq!(cache.repeated_window(1, 0, 4096, 9), Some(0));
        cache.fill(1, Some(0), &[0; PAGE_BYTES], 9);
        assert_eq!(cache.stats.window_history_misses, 0);
        assert_eq!(cache.repeated_window(1, 3 * WINDOW_UNIT, 4096, 9), Some(3));
        cache.fill(1, Some(3), &[3; PAGE_BYTES], 9);
        assert_eq!(cache.get_through_eof(1, 0, 1, 9), None);
        assert_eq!(cache.repeated_window(1, 0, 4096, 9), Some(0));
        assert_eq!(cache.stats.window_history_misses, 2);
        cache.max_bytes = 4 * PAGE_BYTES + BITMAP_BYTES;
        cache.fill(1, Some(0), &[0; PAGE_BYTES], 9);
        assert_eq!(cache.window_misses[0].unwrap().displaced_len, 0);
        assert_eq!(cache.sample().residency.cluster_windows, 4);
        assert_eq!(cache.get_through_eof(1, 0, 1, 9), Some(vec![0]));
        cache.invalidate(1);
        assert_eq!(cache.repeated_window(1, 0, 4096, 9), None);
    }

    #[test]
    fn three_interiors_share_a_slot_without_covering_gaps_or_proving_eof() {
        assert_eq!(size_of::<Option<WindowMiss>>(), 88);
        assert_eq!(size_of::<ReadCacheEntry>(), 32);
        for pages in [[1, 2, 257], [257, 1, 2], [2, 257, 1], [257, 2, 1]] {
            let mut cache = interior_cycle(pages, 12288);
            assert_eq!(cache.used_bytes(), 12288);
            assert_eq!(cache.order, [1]);
            assert_eq!(cache.sample().residency.windows, 3);
            for page in pages {
                let offset = u64::from(page) * WINDOW_UNIT;
                assert_eq!(cache.get_through_eof(1, offset, 4096, 9), Some(vec![page as u8; 4096]));
                assert_eq!(cache.get_range(1, offset, 4096, 9), None);
                assert_eq!(cache.get_through_eof(1, offset, 4096, 10), None);
            }
            assert_eq!(cache.get_through_eof(1, 8190, 4, 9), Some(vec![1, 1, 2, 2]));
            assert_eq!(cache.get_through_eof(1, 12287, 2, 9), None);
            assert_eq!(cache.get_through_eof(1, 257 * WINDOW_UNIT, 4097, 9), None);
            assert_eq!(cache.stats.window_hits, 4);
            cache.invalidate(1);
            assert_eq!(cache.used_bytes(), 0);
            assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 4096, 9), None);
        }
    }

    #[test]
    fn displaced_page_supplies_demand_but_not_payload() {
        let mut cache = interior_cycle([4, 8, 12], 12288);
        let pos = |p: u32| u64::from(p) * WINDOW_UNIT;
        for page in [4, 8] {
            assert!(cache.get_through_eof(1, pos(page), 4096, 9).is_some());
        }
        for page in 13..=21 {
            assert_eq!(cache.repeated_window(1, pos(page), 4096, 9), None);
            let repeat = cache.repeated_window(1, pos(page), 4096, 9);
            assert_eq!(repeat, Some(page));
            cache.fill(1, repeat, &[page as u8; 4096], 9);
        }
        // Only the eight displaced offsets remain. A scan cannot insert
        // itself or turn the oldest displaced page into a repeat.
        for page in 40..60 {
            assert_eq!(cache.repeated_window(1, pos(page), 4096, 9), None);
        }
        assert_eq!(cache.repeated_window(1, pos(12), 4096, 9), None);
        assert_eq!(cache.get_through_eof(1, pos(13), 4096, 9), None);
        assert_eq!(cache.repeated_window(1, pos(13), 4096, 9), Some(13));
        assert_eq!(cache.get_through_eof(1, pos(13), 4096, 9), None);
        cache.fill(1, Some(13), &[13; 4096], 9);
        assert_eq!(cache.get_through_eof(1, pos(13), 4096, 9), Some(vec![13; 4096]));
        assert_eq!(cache.window_misses[0].unwrap().displaced, [21, 20, 19, 18, 17, 16, 15, 14]);
        assert_eq!(cache.used_bytes(), 12288);
        assert_eq!(cache.stats.hits, 3);
        assert_eq!(cache.stats.misses, 2);
    }

    fn grow_returning_pages(cache: &mut ReadCache) {
        let pages = [64_u32, 65, 66];
        let pos = |p: u32| u64::from(p) * WINDOW_UNIT;
        for page in pages {
            assert_eq!(cache.repeated_window(1, pos(page), 4096, 9), None);
        }
        for page in pages {
            assert_eq!(cache.repeated_window(1, pos(page), 4096, 9), Some(page));
            cache.fill(1, Some(page), &[page as u8; PAGE_BYTES], 9);
        }
        for page in [68, 127, 74, 73, 72] {
            for fixed in [64, 65] {
                assert!(cache.get_through_eof(1, pos(fixed), 1, 9).is_some());
            }
            assert_eq!(cache.repeated_window(1, pos(page), 4096, 9), None);
            assert_eq!(cache.repeated_window(1, pos(page), 4096, 9), Some(page));
            cache.fill(1, Some(page), &[page as u8; PAGE_BYTES], 9);
        }
        assert_eq!(cache.used_bytes(), 3 * PAGE_BYTES);
        for page in [66, 68, 127, 74, 73] {
            assert_eq!(cache.repeated_window(1, pos(page), 4096, 9), Some(page));
            cache.fill(1, Some(page), &[page as u8; PAGE_BYTES], 9);
        }
    }

    #[test]
    fn cold_loops_warm_after_two_passes_without_displacement() {
        let starts = [64_u32, 127, 88, 75, 120, 65, 103, 95];
        for width in 4..=starts.len() {
            let mut cache = ReadCache::new(1);
            for pass in 0..2 {
                for &page in &starts[..width] {
                    let pos = u64::from(page) * WINDOW_UNIT;
                    assert_eq!(cache.get_through_eof(1, pos, 4096, 9), None);
                    let hint = cache.repeated_window(1, pos, 4096, 9);
                    assert_eq!(hint, (pass == 1).then_some(page));
                    if hint.is_some() {
                        // Another file can miss while this read is in flight.
                        cache.repeated_window(2, pos, 4096, 9);
                        cache.fill(1, hint, &[page as u8; PAGE_BYTES], 9);
                    }
                }
                if pass == 0 {
                    assert_eq!(cache.used_bytes(), 0);
                }
            }
            assert_eq!(cache.used_bytes(), width * PAGE_BYTES + BITMAP_BYTES);
            for &page in &starts[..width] {
                let expected = vec![page as u8; PAGE_BYTES];
                assert_eq!(cache.get_through_eof(1, u64::from(page) * WINDOW_UNIT, 4096, 9), Some(expected));
            }
            assert_eq!(cache.stats.window_hits, width as u64);
            assert_eq!(cache.stats.window_history_misses, 0);
            assert_eq!(cache.stats.window_displacements, 0);
        }
    }

    #[test]
    fn cold_loop_evidence_drops_distant_pages_and_respects_fences() {
        let mut cache = ReadCache::new(1);
        for page in 1..=512 {
            assert_eq!(cache.repeated_window(1, page * WINDOW_UNIT, 4096, 1), None);
        }
        assert_eq!(cache.used_bytes(), 0);
        for reset in 0..6 {
            cache.clear();
            for page in 1..=63 {
                assert_eq!(cache.repeated_window(1, page * WINDOW_UNIT, 4096, 1), None);
            }
            match reset {
                0 => assert_eq!(cache.repeated_window(1, u64::from(u32::MAX) * WINDOW_UNIT, 4096, 1), None),
                1 => assert_eq!(cache.repeated_window(1, 129 * WINDOW_UNIT, 4096, 1), None),
                2 => assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 8192, 1), None),
                3 => assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 4096, 2), None),
                4 => cache.invalidate(1),
                _ => cache.clear(),
            }
            assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 4096, 1), None);
        }
    }

    #[test]
    fn shifting_demand_discards_only_slots_outside_the_new_span() {
        for base in [0_u32, 63, 128, u32::MAX - 127] {
            for page in [1, 64, 65, 127, 128, 191, u32::MAX] {
                for slot in 0..128 {
                    let (next, mask) = shift_span(base, 1_u128 << slot, page);
                    assert!(next <= page && page - next < 128);
                    let relative = (base + slot).checked_sub(next);
                    let expected = relative.and_then(|n| 1_u128.checked_shl(n)).unwrap_or(0);
                    assert_eq!(mask, expected);
                }
            }
        }
    }

    #[test]
    fn rebasing_preserves_hot_slots_and_packed_gaps_under_pressure() {
        let mut cache = interior_cycle([130, 131, 135], 4 * PAGE_BYTES + BITMAP_BYTES);
        let entry = cache.data.get_mut(&1).unwrap();
        let page = [128_u8; PAGE_BYTES];
        assert_eq!(entry.grow_cluster(128, &page, 4096, None), None);
        assert_eq!(entry.grow_cluster(128, &page, 4104, None), Some(4104));
        let pos = |p: u32| u64::from(p) * WINDOW_UNIT;
        for p in [128, 130] {
            assert_eq!(cache.get_through_eof(1, pos(p), 1, 9), Some(vec![p as u8]));
        }
        let entry = cache.data.get_mut(&1).unwrap();
        let ptr = entry.bytes.as_ptr();
        assert_eq!(entry.replace_cluster_page(127, &[127; PAGE_BYTES]), Some(131));
        assert_eq!(entry.replace_cluster_page(191, &[191; PAGE_BYTES]), None);
        assert_eq!(entry.bytes.as_ptr(), ptr);
        for p in [127, 128, 130, 135] {
            assert_eq!(cache.get_through_eof(1, pos(p), 4096, 9), Some(vec![p as u8; PAGE_BYTES]));
        }
        assert_eq!(cache.get_through_eof(1, pos(128) - 1, 2, 9), Some(vec![127, 128]));
        assert_eq!(cache.get_through_eof(1, pos(131) - 1, 2, 9), None);
        assert_eq!(cache.get_through_eof(1, pos(127), 1, 10), None);
    }

    #[test]
    fn full_region_packs_out_of_order_pages_and_obeys_the_last_byte_of_credit() {
        use tidefs_cache_core::GovernorConfig;
        let table = ReadCache::new(1).prepare_tables(1).unwrap().bytes as u64;
        let spans = [(64_u32, 64_u32, 23), (96, 64, 23), (96, 65, 1), (0, 128, 23), (129, 128, 1)];
        for ((base, width, stride), full) in spans.into_iter().flat_map(|span| [(span, false), (span, true)]) {
            let bitmap = if width > 64 { WIDE_BITMAP_BYTES } else { BITMAP_BYTES };
            let charge = table + bitmap as u64 + u64::from(width) * WINDOW_UNIT;
            let limit = charge - u64::from(!full);
            let governor = Governor::new(GovernorConfig {
                total_budget_bytes: 2 * limit,
                data_cache_fraction: 1.0,
                meta_cache_fraction: 0.0,
                dirty_bytes_fraction: 0.0,
                inode_state_fraction: 0.0,
                cluster_queues_fraction: 0.0,
                misc_fraction: 0.0,
                auto_tune: false,
            }).unwrap();
            let mut cache = ReadCache::new(1);
            assert!(cache.set_budget(governor.clone(), [1; 16].into()));
            for pass in 0..2 {
                for n in 0..width {
                    let page = base + (n * stride) % width;
                    let pos = u64::from(page) * WINDOW_UNIT;
                    let demand = cache.repeated_window(1, pos, 4096, 9);
                    assert_eq!(demand, (pass == 1).then_some(page));
                    if demand.is_some() {
                        cache.fill(1, demand, &[page as u8; PAGE_BYTES], 9);
                    }
                    assert!(governor.total_used() <= limit);
                }
                if pass == 0 {
                    assert_eq!(governor.total_used(), 0);
                }
            }
            let count = u64::from(width) - u64::from(!full);
            let held = cache.sample().residency;
            assert_eq!(held.windows, count);
            let tail = if count > 64 { WIDE_BITMAP_BYTES } else { BITMAP_BYTES };
            assert_eq!(held.table_bytes, table + tail as u64);
            assert_eq!(governor.total_used(), held.table_bytes + count * WINDOW_UNIT);
            if width == 65 && !full {
                assert_eq!(cache.stats.window_refused_fills, 1);
                assert_eq!(cache.stats.window_displacements, 0);
                assert_eq!(cache.get_through_eof(1, u64::from(base) * WINDOW_UNIT, 1, 9), Some(vec![base as u8]));
            }
            let start = u64::from(base) * WINDOW_UNIT;
            let size = width * PAGE_BYTES as u32;
            let expected = (base..base + width).flat_map(|p| [p as u8; PAGE_BYTES]).collect::<Vec<_>>();
            assert_eq!(cache.get_through_eof(1, start, size, 9), full.then_some(expected));
            assert_eq!(cache.get_through_eof(1, start, size + 1, 9), None);
            cache.invalidate(1);
            assert_eq!(governor.total_used(), 0);
        }
    }

    #[test]
    fn mixed_header_pair_uses_exact_credit_and_only_joins_adjacent_bytes() {
        use tidefs_cache_core::GovernorConfig;
        let table = ReadCache::new(1).prepare_tables(1).unwrap().bytes as u64;
        for (page, width) in [(1_u32, 8192_usize), (32, 65536), (u32::MAX, 131072)] {
            let charge = table + WINDOW_UNIT + width as u64;
            for (head_first, full) in [(true, true), (true, false), (false, true), (false, false)] {
                let limit = charge - u64::from(!full);
                let governor = Governor::new(GovernorConfig {
                    total_budget_bytes: 2 * limit,
                    data_cache_fraction: 1.0,
                    meta_cache_fraction: 0.0,
                    dirty_bytes_fraction: 0.0,
                    inode_state_fraction: 0.0,
                    cluster_queues_fraction: 0.0,
                    misc_fraction: 0.0,
                    auto_tune: false,
                }).unwrap();
                let mut cache = ReadCache::new(1);
                assert!(cache.set_budget(governor.clone(), [1; 16].into()));
                let start = u64::from(page) * WINDOW_UNIT;
                let mut reads = [(0, PAGE_BYTES, 1_u8), (start, width, 2)];
                if !head_first {
                    reads.reverse();
                }
                for pass in 0..2 {
                    for &(offset, size, byte) in &reads {
                        let window = cache.repeated_window(1, offset, size as u32, 9);
                        assert_eq!(window, (pass == 1).then_some((offset / WINDOW_UNIT) as u32));
                        if window.is_some() {
                            cache.fill(1, window, &vec![byte; size], 9);
                        }
                    }
                }
                let held = cache.sample().residency;
                let large = u64::from(full || !head_first);
                assert_eq!((held.windows, held.two_window_entries), (1 + u64::from(full), u64::from(full)));
                assert_eq!((held.large_windows, held.large_window_bytes), (large, large * width as u64));
                assert_eq!(governor.total_used(), if full { charge } else { table + reads[0].1 as u64 });
                assert_eq!(cache.stats.window_refused_fills, u64::from(!full));
                for (index, &(offset, size, byte)) in reads.iter().enumerate() {
                    assert_eq!(cache.get_through_eof(1, offset, size as u32, 9),
                               (full || index == 0).then(|| vec![byte; size]));
                    assert_eq!(cache.get_through_eof(1, offset, 1, 10), None);
                }
                assert_eq!(cache.get_through_eof(1, WINDOW_UNIT - 1, 2, 9),
                           (full && page == 1).then_some(vec![1, 2]));
                assert_eq!(cache.get_through_eof(1, start + width as u64 - 1, 2, 9), None);
                cache.invalidate(1);
                assert_eq!(governor.total_used(), 0);
            }
        }
    }

    #[test]
    fn mixed_groups_keep_the_prefix_out_of_the_bitmap_and_body_preferences() {
        let width = 8192;
        let start = |i: u32| u64::from(i) * width as u64;
        for count in 2..=4 {
            for first in [true, false] {
                let mut cache = ReadCache::new(1);
                let mut positions = vec![3_u32, 1, 2, 68];
                positions.truncate(count);
                positions.insert(if first { 0 } else { count }, 0);
                for pass in 0..2 {
                    for &index in &positions {
                        let size = if index == 0 { PAGE_BYTES } else { width };
                        let demand = cache.repeated_window(1, start(index), size as u32, 9);
                        assert_eq!(demand, (pass == 1).then_some(index * 2));
                        if demand.is_some() {
                            cache.fill(1, demand, &vec![index as u8; size], 9);
                        }
                    }
                }
                let tail = if count == 4 { WIDE_BITMAP_BYTES } else { BITMAP_BYTES };
                let held = cache.sample().residency;
                assert_eq!(held.large_windows, count as u64);
                assert_eq!(held.large_window_bytes, (count * width) as u64);
                assert_eq!(held.windows, count as u64 + 1);
                assert_eq!(held.three_window_entries, u64::from(count == 2));
                assert_eq!(held.cluster_windows, if count == 2 { 0 } else { count as u64 + 1 });
                assert_eq!(cache.used_bytes(), PAGE_BYTES + count * width + tail);
                assert_eq!(cache.get_through_eof(1, WINDOW_UNIT - 1, 2, 9), None);
                assert_eq!(cache.get_through_eof(1, start(1) - 1, 2, 9), None);
                assert_eq!(cache.get_through_eof(1, start(2) - 1, 2, 9),
                           (count >= 3).then_some(vec![1, 2]));
                for &index in &positions {
                    assert_eq!(cache.get_through_eof(1, start(index), 1, 9), Some(vec![index as u8]));
                }
                assert_eq!(cache.get_through_eof(1, start(3), 1, 9), Some(vec![3]));
                assert_eq!(cache.get_through_eof(1, 0, 1, 9), Some(vec![0]));
                if count == 4 {
                    let entry = cache.data.get_mut(&1).unwrap();
                    assert!(entry.replace_cluster_page(8, &vec![4; width]).is_some());
                    assert_eq!(cache.get_through_eof(1, start(4), 1, 9), Some(vec![4]));
                    assert_eq!(cache.get_through_eof(1, start(3), 1, 9), Some(vec![3]));
                }
                let saved = (count - 1) * width + tail;
                cache.trim_clock_head(saved, 0);
                assert_eq!(cache.stats.window_trim_bytes, saved as u64);
                assert_eq!(cache.used_bytes(), PAGE_BYTES + width);
                assert_eq!(cache.get_through_eof(1, start(3), 1, 9), Some(vec![3]));
                assert_eq!(cache.get_through_eof(1, 0, 1, 9), Some(vec![0]));
                assert_eq!(cache.get_through_eof(1, start(1), 1, 9), None);
                assert_eq!(cache.get_through_eof(1, 0, 1, 10), None);
            }
        }
    }

    #[test]
    fn mixed_group_requires_the_last_byte_of_partition_credit() {
        use tidefs_cache_core::GovernorConfig;
        let table = ReadCache::new(1).prepare_tables(1).unwrap().bytes as u64;
        let charge = table + WINDOW_UNIT + 2 * 8192 + BITMAP_BYTES as u64;
        for limit in [charge - 1, charge] {
            let governor = Governor::new(GovernorConfig {
                total_budget_bytes: 2 * limit,
                data_cache_fraction: 1.0,
                meta_cache_fraction: 0.0,
                dirty_bytes_fraction: 0.0,
                inode_state_fraction: 0.0,
                cluster_queues_fraction: 0.0,
                misc_fraction: 0.0,
                auto_tune: false,
            }).unwrap();
            let mut cache = ReadCache::new(1);
            assert!(cache.set_budget(governor.clone(), [1; 16].into()));
            cache.fill(1, Some(2), &[1; 8192], 9);
            cache.fill(1, Some(4), &[2; 8192], 9);
            cache.fill(1, Some(0), &[0; PAGE_BYTES], 9);
            let full = limit == charge;
            assert_eq!(governor.total_used(), if full { charge } else { table + 2 * 8192 });
            assert_eq!(cache.get_through_eof(1, 0, 1, 9), full.then_some(vec![0]));
            assert_eq!(cache.get_through_eof(1, 16383, 2, 9), Some(vec![1, 2]));
            assert_eq!(cache.stats.window_refused_fills, u64::from(!full));
            if full {
                cache.fill(1, Some(6), &[3; 8192], 9);
                assert_eq!(cache.stats.window_refused_fills, 1);
                assert_eq!(cache.get_through_eof(1, 16383, 2, 9), Some(vec![1, 2]));
            }
            cache.invalidate(1);
            assert_eq!(governor.total_used(), 0);
        }
    }

    #[test]
    fn mixed_header_demand_never_crosses_generation_or_displaces_a_large_cluster() {
        let mut cache = ReadCache::with_byte_limit(1, 4 * 8192 + BITMAP_BYTES + PAGE_BYTES - 1);
        assert_eq!(cache.repeated_window(1, 0, 4096, 8), None);
        assert_eq!(cache.repeated_window(1, 8192, 8192, 9), None);
        assert_eq!(cache.repeated_window(1, 0, 4096, 9), None);
        assert_eq!(cache.repeated_window(1, 0, 8192, 9), None);
        assert_eq!(cache.repeated_window(1, 0, 4096, 9), None);
        cache.invalidate(1);
        for _ in 0..2 {
            for page in [2, 4, 6, 8] {
                let demand = cache.repeated_window(1, page * WINDOW_UNIT, 8192, 9);
                if demand.is_some() {
                    cache.fill(1, demand, &[2; 8192], 9);
                }
            }
        }
        cache.fill(1, Some(0), &[1; PAGE_BYTES], 9);
        assert_eq!(cache.sample().residency.large_windows, 4);
        assert_eq!(cache.stats.window_refused_fills, 1);
        assert_eq!(cache.get_through_eof(1, 8192, 32768, 9), Some(vec![2; 32768]));
    }

    #[test]
    fn packed_batches_preserve_byte_offsets_credit_and_gaps() {
        for width in [8192, 16384, 32768, 65536, 131072] {
            let pos = |index: u64| index * width as u64;
            let stride = (width / PAGE_BYTES) as u32;
            let limit = 8 * width + BITMAP_BYTES;
            let mut cache = ReadCache::with_byte_limit(1, limit);
            for pass in 0..2 {
                for index in [0_u32, 2, 1, 7, 6, 4, 8, 5] {
                    let page = index * stride;
                    let demand = cache.repeated_window(1, pos(index.into()), width as u32, 9);
                    assert_eq!(demand, (pass == 1).then_some(page));
                    if demand.is_some() {
                        cache.fill(1, demand, &vec![index as u8; width], 9);
                    }
                }
            }
            assert_eq!(cache.used_bytes(), limit);
            let now = cache.sample().residency;
            assert_eq!((now.cluster_windows, now.window_bytes), (8, pos(8)));
            assert_eq!((now.large_windows, now.large_window_bytes), (8, pos(8)));
            assert_eq!(cache.get_through_eof(1, pos(3) - 1, 2, 9), None);
            assert_eq!(cache.get_through_eof(1, pos(4) - 1, 2, 9), None);
            assert_eq!(cache.get_through_eof(1, pos(9) - 1, 2, 9), None);
            assert_eq!(cache.get_through_eof(1, pos(1) - 1, 2, 9), Some(vec![0, 1]));
            assert_eq!(cache.get_through_eof(1, pos(8) - 1, 2, 9), Some(vec![7, 8]));
            assert_eq!(cache.get_through_eof(1, pos(8), 1, 10), None);
            let entry = cache.data.get_mut(&1).unwrap();
            let old = entry.bytes.clone();
            assert_eq!(entry.grow_cluster(9 * stride, &vec![9; width], width - 1, None), None);
            assert_eq!(entry.grow_cluster(9 * stride, &[9; PAGE_BYTES], width, None), None);
            assert_eq!(entry.replace_cluster_page(9 * stride + 1, &vec![9; width]), None);
            assert_eq!(entry.bytes, old);
            assert_eq!(entry.replace_cluster_page(9 * stride, &vec![9; width]), Some(stride));
            let saved = 6 * width + BITMAP_BYTES;
            assert_eq!(entry.trim_to_pair(saved, 0), Some(saved));
            assert_eq!(cache.get_through_eof(1, pos(7), 1, 9), Some(vec![7]));
            assert_eq!(cache.get_through_eof(1, 0, 1, 9), Some(vec![0]));
            assert_eq!(cache.get_through_eof(1, pos(9), 1, 9), None);
        }
    }

    #[test]
    fn packed_batches_stop_growing_at_one_mib() {
        let mut cache = ReadCache::new(1);
        let width = 128 * 1024;
        for pass in 0..2 {
            for index in 1..=9 {
                let demand = cache.repeated_window(1, index * width, width as u32, 9);
                assert_eq!(demand.is_some(), pass == 1);
                if demand.is_some() {
                    cache.fill(1, demand, &vec![index as u8; width as usize], 9);
                }
            }
        }
        assert_eq!(cache.sample().residency.cluster_windows, 8);
        assert_eq!(cache.stats.window_displacements, 1);
        assert_eq!(cache.used_bytes(), MAX_CLUSTER_PAYLOAD + BITMAP_BYTES);
        assert_eq!(cache.get_through_eof(1, 9 * width, 1, 9), Some(vec![9]));
        cache.invalidate(1);
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn wide_sparse_span_keeps_high_bits_across_replacement_and_trim() {
        let mut cache = interior_cycle([5, 6, 8], 4 * PAGE_BYTES + WIDE_BITMAP_BYTES);
        let entry = cache.data.get_mut(&1).unwrap();
        let growth = PAGE_BYTES + WIDE_BITMAP_BYTES;
        assert_eq!(entry.grow_cluster(132, &[132; PAGE_BYTES], growth - 1, None), None);
        assert_eq!(entry.grow_cluster(132, &[132; PAGE_BYTES], growth, None), Some(growth));
        let pos = |p: u64| p * WINDOW_UNIT;
        assert_eq!(cache.get_through_eof(1, pos(132) - 1, 2, 9), None);
        assert_eq!(cache.get_through_eof(1, pos(133) - 1, 2, 9), None);
        for p in [5, 132] {
            assert_eq!(cache.get_through_eof(1, pos(p), 1, 9), Some(vec![p as u8]));
        }
        let entry = cache.data.get_mut(&1).unwrap();
        assert_eq!(entry.replace_cluster_page(131, &[131; PAGE_BYTES]), Some(6));
        assert_eq!(entry.replace_cluster_page(133, &[133; PAGE_BYTES]), None);
        assert_eq!(cache.get_through_eof(1, pos(132) - 1, 2, 9), Some(vec![131, 132]));
        let saved = 2 * PAGE_BYTES + WIDE_BITMAP_BYTES;
        let entry = cache.data.get_mut(&1).unwrap();
        assert_eq!(entry.trim_to_pair(saved, 0), Some(saved));
        assert_eq!(cache.get_through_eof(1, pos(132) - 1, 2, 9), Some(vec![131, 132]));
        assert_eq!(cache.get_through_eof(1, pos(5), 1, 9), None);
    }

    #[test]
    fn funded_cluster_packs_exact_ranges_and_stops_at_gaps() {
        let mut cache = ReadCache::new(1);
        grow_returning_pages(&mut cache);
        let pos = |p: u32| u64::from(p) * WINDOW_UNIT;
        assert_eq!(cache.used_bytes(), 8 * PAGE_BYTES + BITMAP_BYTES);
        let now = cache.sample().residency;
        assert_eq!((now.cluster_entries, now.cluster_windows, now.windows), (1, 8, 8));
        assert_eq!((now.large_windows, now.large_window_bytes), (0, 0));
        assert_eq!(now.three_window_entries, 0);
        assert_eq!(now.table_bytes, cache.table_bytes() as u64 + 8);
        assert_eq!((now.window_bytes, now.two_chance_bytes), (32768, 32768));
        assert_eq!(cache.stats.window_displacements, 5);
        assert_eq!(cache.order, [1]);
        for p in 63..=128 {
            let expected = [64, 65, 66, 68, 72, 73, 74, 127].contains(&p).then(|| vec![p as u8; PAGE_BYTES]);
            assert_eq!(cache.get_through_eof(1, pos(p), 4096, 9), expected);
        }
        assert_eq!(cache.get_through_eof(1, pos(65) - 1, 3, 9), Some(vec![64, 65, 65]));
        assert_eq!(cache.get_through_eof(1, pos(67) - 1, 2, 9), None);
        assert_eq!(cache.get_through_eof(1, pos(127), 4097, 9), None);
        assert_eq!(cache.get_through_eof(1, pos(64), 1, 10), None);
        assert_eq!(cache.get_range(1, pos(65), 1, 9), None);
        let joined = [vec![72; 4096], vec![73; 4096], vec![74; 4096]].concat();
        assert_eq!(cache.get_through_eof(1, pos(72), 12288, 9), Some(joined));
        // A tight byte limit forces in-place turnover even with spare slots.
        cache.max_bytes = cache.used_bytes();
        let ptr = cache.data[&1].bytes.as_ptr();
        for page in [69, 64, 90, 66] {
            for anchor in [72, 127] {
                assert_eq!(cache.get_through_eof(1, pos(anchor), 1, 9), Some(vec![anchor as u8]));
            }
            cache.fill(1, Some(page), &[page as u8; PAGE_BYTES], 9);
            assert_eq!(cache.data[&1].bytes.as_ptr(), ptr);
            assert_eq!(cache.get_through_eof(1, pos(page), 4096, 9), Some(vec![page as u8; PAGE_BYTES]));
        }
        assert_eq!(cache.used_bytes(), 32776);
        cache.fill(1, Some(127), &[7; 4096], 10);
        assert_eq!(cache.used_bytes(), 4096);
        assert_eq!(cache.get_through_eof(1, pos(72), 1, 10), None);
        assert_eq!(cache.sample().residency.cluster_entries, 0);
    }

    #[test]
    fn byte_pressure_keeps_the_preferred_pages_and_the_next_file() {
        let mut cache = ReadCache::with_byte_limit(3, 10 * PAGE_BYTES + BITMAP_BYTES);
        grow_returning_pages(&mut cache);
        cache.insert(2, &[2; 2 * PAGE_BYTES], 9);
        let pos = |p: u32| u64::from(p) * WINDOW_UNIT;
        for p in [127, 65] {
            assert_eq!(cache.get_through_eof(1, pos(p), 1, 9), Some(vec![p as u8]));
        }
        cache.insert(3, &[3; 4 * PAGE_BYTES], 9);
        assert_eq!(cache.stats.window_trims, 1);
        assert_eq!(cache.stats.window_trim_bytes, 6 * WINDOW_UNIT + 8);
        assert_eq!(cache.stats.evictions, 0);
        assert_eq!(cache.order, [2, 1, 3]);
        assert_eq!(cache.used_bytes(), 8 * PAGE_BYTES);
        assert_eq!(cache.data[&1].layout, CopyLayout::PairPreferLower);
        assert_eq!(cache.data[&1].chances, 1);
        assert!(cache.window_hint(1).is_none());
        for p in [65, 127] {
            assert_eq!(cache.get_through_eof(1, pos(p), 4096, 9), Some(vec![p as u8; PAGE_BYTES]));
        }
        assert_eq!(cache.get_through_eof(1, pos(66) - 1, 2, 9), None);
        assert_eq!(cache.get_through_eof(1, pos(127), 1, 10), None);
        let full = ReadCacheStats {
            window_trims: u64::MAX, window_trim_bytes: u64::MAX, ..Default::default()
        };
        let total = full.plus(cache.stats);
        assert_eq!((total.window_trims, total.window_trim_bytes), (u64::MAX, u64::MAX));
    }

    #[test]
    fn small_fills_table_growth_and_entry_pressure_do_not_force_a_trim() {
        let mut cache = ReadCache::new(1);
        grow_returning_pages(&mut cache);
        let entry = cache.data.get_mut(&1).unwrap();
        let ptr = entry.bytes.as_ptr();
        assert_eq!(entry.trim_to_pair(PAGE_BYTES, 0), None);
        assert_eq!(entry.trim_to_pair(6 * PAGE_BYTES, BITMAP_BYTES + 1), None);
        assert_eq!(entry.bytes.as_ptr(), ptr);
        cache.max_bytes = cache.used_bytes();
        cache.insert(2, &[2; 4 * PAGE_BYTES], 9);
        assert_eq!(cache.stats.window_trims, 0);
        assert_eq!(cache.stats.evictions, 1);
        assert_eq!(cache.order, [2]);
    }

    #[test]
    fn cluster_index_needs_pool_and_dataset_credit_and_releases_both() {
        use tidefs_cache_core::GovernorConfig;
        let table = ReadCache::new(1).prepare_tables(1).unwrap().bytes as u64;
        for (limit, expected) in [(16391, 12288), (16392, 16392), (32776, 32776)] {
            let governor = Governor::new(GovernorConfig {
                total_budget_bytes: 2 * (table + limit),
                data_cache_fraction: 1.0,
                meta_cache_fraction: 0.0,
                dirty_bytes_fraction: 0.0,
                inode_state_fraction: 0.0,
                cluster_queues_fraction: 0.0,
                misc_fraction: 0.0,
                auto_tune: false,
            }).unwrap();
            let mut cache = ReadCache::new(1);
            assert!(cache.set_budget(governor.clone(), [1; 16].into()));
            grow_returning_pages(&mut cache);
            let now = cache.sample().residency;
            assert_eq!(governor.total_used(), table + expected);
            assert_eq!(now.table_bytes + now.window_bytes, governor.total_used());
            assert_eq!(now.windows, expected / WINDOW_UNIT);
            cache.invalidate(1);
            assert_eq!(governor.total_used(), 0);
        }
    }

    #[test]
    fn history_misses_and_displacements_count_independent_events() {
        let mut cache = interior_cycle([4, 8, 12], 12288);
        let offset = 12 * WINDOW_UNIT;
        assert_eq!(cache.stats.window_displacements, 0);
        // Refreshing a range that another reader installed displaces nothing.
        cache.fill(1, Some(12), &[12; 4096], 9);
        assert_eq!(cache.stats.window_displacements, 0);
        cache.fill(1, Some(17), &[17; 4096], 9);
        assert_eq!(cache.stats.window_displacements, 1);
        assert_eq!(cache.stats.window_history_misses, 0);
        // A backend error on the first attempt means no fill. Both probes
        // must count as misses, including the immediate retry.
        for attempt in 1..=2 {
            assert_eq!(cache.get_through_eof(1, offset, 4096, 9), None);
            assert_eq!(cache.repeated_window(1, offset, 4096, 9), Some(12));
            assert_eq!(cache.stats.window_history_misses, attempt);
            assert_eq!(cache.stats.misses, attempt);
            assert_eq!(cache.stats.window_displacements, 1);
            assert_eq!(cache.stats.hits, 0);
        }
        cache.fill(1, Some(12), &[12; 4096], 9);
        assert!(cache.get_through_eof(1, offset, 4096, 9).is_some());
        cache.invalidate(1);
        let retired = cache.stats;
        assert_eq!(retired.window_history_misses, 2);
        assert_eq!(retired.window_displacements, 2);
        let combined = retired.plus(retired);
        assert_eq!(combined.window_history_misses, 4);
        assert_eq!(combined.window_displacements, 4);
        let full = ReadCacheStats {
            misses: u64::MAX,
            fills: u64::MAX,
            window_fills: u64::MAX,
            window_history_misses: u64::MAX,
            window_displacements: u64::MAX,
            ..ReadCacheStats::default()
        };
        assert_eq!(full.plus(retired).window_history_misses, u64::MAX);
        assert_eq!(full.plus(retired).window_displacements, u64::MAX);
    }

    #[test]
    fn displacement_follows_the_hint_across_an_interleaved_engine_read() {
        let mut cache = interior_cycle([4, 8, 12], 12288);
        // Hit 4 and 8 before moving the last range. Interleave a different
        // inode between each repeat decision and the corresponding fill.
        for page in [4, 8] {
            assert!(cache.get_through_eof(1, page * WINDOW_UNIT, 4096, 9).is_some());
        }
        for page in [17_u32, 18, 19, 20, 12] {
            let pos = u64::from(page) * WINDOW_UNIT;
            if page != 12 {
                assert_eq!(cache.repeated_window(1, pos, 4096, 9), None);
            }
            let repeat = cache.repeated_window(1, pos, 4096, 9);
            assert_eq!(repeat, Some(page));
            assert_eq!(cache.repeated_window(2, pos, 4096, 9), None);
            cache.fill(1, repeat, &[page as u8; 4096], 9);
        }
        assert_eq!(cache.window_misses[0].unwrap().displaced, [0; DISPLACED_PAGES]);
        assert_eq!(cache.window_misses[1].unwrap().displaced, [20, 19, 18, 17, 0, 0, 0, 0]);
    }

    #[test]
    fn displacement_does_not_cross_inode_length_generation_or_eviction() {
        for change in 0..6 {
            let mut cache = interior_cycle([4, 8, 12], 12288);
            cache.fill(1, Some(17), &[17; 4096], 9);
            let page = cache.window_misses[0].unwrap().displaced[0];
            assert_ne!(page, 0);
            let offset = u64::from(page) * WINDOW_UNIT;
            // Age the page out of ordinary miss evidence before testing
            // the separate displacement history.
            for scan in 40..44 {
                assert_eq!(cache.repeated_window(1, scan * WINDOW_UNIT, 4096, 9), None);
            }
            match change {
                0 => assert_eq!(cache.repeated_window(2, offset, 4096, 9), None),
                1 => assert_eq!(cache.repeated_window(1, offset, 8192, 9), None),
                2 => assert_eq!(cache.repeated_window(1, offset, 4096, 10), None),
                3 => cache.invalidate(1),
                4 => cache.clear(),
                _ => cache.insert(2, b"new", 9),
            }
            if change != 0 {
                assert_eq!(cache.repeated_window(1, offset, 4096, 9), None);
            }
        }
    }

    #[test]
    fn triple_turnover_keeps_two_distinct_hits_in_every_order() {
        let pages = [3_u32, 7, 11];
        let start = |page: u32| u64::from(page) * WINDOW_UNIT;
        for a in pages {
            for b in pages.into_iter().filter(|&p| p != a) {
                let dropped = pages.into_iter().find(|&p| p != a && p != b).unwrap();
                for next in [1, 5, 9, 13] {
                    let mut cache = interior_cycle(pages, 12288);
                    let address = cache.data[&1].bytes.as_ptr();
                    for p in [a, b, b] {
                        assert_eq!(cache.get_through_eof(1, start(p), 1, 9), Some(vec![p as u8]));
                    }
                    assert_eq!(cache.get_through_eof(1, start(dropped), 4097, 9), None);
                    cache.fill(1, Some(next), &[next as u8; 4096], 9);
                    assert_eq!(cache.used_bytes(), 12288);
                    assert_eq!(cache.data[&1].bytes.as_ptr(), address);
                    assert_eq!(cache.data[&1].chances, 2);
                    assert_eq!(cache.order, [1]);
                    assert_eq!(cache.stats.evictions, 0);
                    assert_eq!(cache.get_through_eof(1, start(dropped), 1, 9), None);
                    for p in [a, b, next] {
                        let expected = vec![p as u8; 4096];
                        assert_eq!(cache.get_through_eof(1, start(p), 4096, 9), Some(expected));
                    }
                    cache.fill(1, Some(15), &[15; 4096], 9);
                    assert_eq!(cache.get_through_eof(1, start(a), 1, 9), None);
                    for p in [b, next, 15] {
                        assert_eq!(cache.get_through_eof(1, start(p), 1, 9), Some(vec![p as u8]));
                    }
                }
            }
        }
    }

    #[test]
    fn triple_turnover_checks_coverage_before_moving_bytes() {
        let mut cache = interior_cycle([4, 5, 6], 12288);
        let entry = cache.data.get_mut(&1).unwrap();
        let before = entry.bytes.clone();
        assert_eq!(entry.replace_third(300, &[8; 4096]), None);
        assert_eq!(entry.replace_third(0, &[8; 4095]), None);
        assert_eq!(entry.replace_third(2, &[8; 4095]), None);
        assert_eq!(entry.bytes, before);
        assert_eq!(entry.replace_third(5, &[55; 4096]), Some(5));
        let full = cache.get_through_eof(1, 4 * WINDOW_UNIT, 12288, 9).unwrap();
        assert_eq!(full, [vec![4; 4096], vec![55; 4096], vec![6; 4096]].concat());
        let entry = cache.data.get_mut(&1).unwrap();
        assert_eq!(entry.replace_third(0, &[8; 4096]), Some(6));
        assert_eq!(cache.get_through_eof(1, 0, 4096, 9), Some(vec![8; 4096]));
        assert_eq!(cache.get_through_eof(1, 0, 4097, 9), None);
        let mut distant = interior_cycle([256, 257, 258], 12288);
        let far = distant.data.get_mut(&1).unwrap();
        let before = far.bytes.clone();
        assert_eq!(far.replace_third(0, &[8; 4096]), None);
        assert_eq!(far.bytes, before);
        cache.fill(1, Some(9), &[9; 4096], 10);
        assert_eq!(cache.used_bytes(), 4096);
        assert_eq!(cache.get_through_eof(1, 4 * WINDOW_UNIT, 4096, 10), None);
    }

    #[test]
    fn cycle_requires_bounded_gaps_and_fresh_credit() {
        for (pages, cap) in [([1, 2, 258], 12288), ([3, 5, 7], 12287)] {
            let cache = interior_cycle(pages, cap);
            assert_eq!(cache.used_bytes(), 8192);
            assert_eq!(cache.sample().residency.windows, 2);
        }
        let mut cache = interior_cycle([4, 3, 2], 12288);
        let all = cache.get_through_eof(1, 2 * WINDOW_UNIT, 12288, 9).unwrap();
        assert_eq!(all, [vec![2; 4096], vec![3; 4096], vec![4; 4096]].concat());
        cache.fill(1, Some(4), b"new", 10);
        assert_eq!(cache.sample().residency.windows, 1);
        assert_eq!(cache.get_through_eof(1, 2 * WINDOW_UNIT, 4096, 10), None);
    }

    #[test]
    fn paired_turnover_reuses_storage_and_keeps_only_the_last_hit() {
        for (kept, dropped) in [(2_u32, 6_u32), (6, 2)] {
            for next in [0_u32, 1, 4, 8] {
                let mut cache = ReadCache::with_byte_limit(1, 8);
                let offset = |page: u32| u64::from(page) * WINDOW_UNIT;
                cache.fill(1, Some(kept), b"kept", 3);
                cache.fill(1, Some(dropped), b"gone", 3);
                let address = cache.data[&1].bytes.as_ptr();
                assert_eq!(cache.get_through_eof(1, offset(kept), 4, 3), Some(b"kept".to_vec()));
                assert_eq!(cache.get_through_eof(1, offset(dropped), 5, 3), None);
                cache.fill(1, Some(next), b"next", 3);
                assert_eq!(cache.data[&1].bytes.as_ptr(), address);
                assert_eq!(cache.data[&1].chances, 1);
                assert_eq!(cache.order, [1]);
                assert_eq!(cache.used_bytes(), 8);
                assert_eq!(cache.stats.window_fills, 3);
                assert_eq!(cache.stats.evictions, 0);
                assert_eq!(cache.get_through_eof(1, offset(dropped), 4, 3), None);
                assert_eq!(cache.get_through_eof(1, offset(kept), 4, 3), Some(b"kept".to_vec()));
                assert_eq!(cache.get_through_eof(1, offset(next), 4, 3), Some(b"next".to_vec()));
                cache.fill(1, Some(dropped), b"edit", 4);
                assert_eq!(cache.sample().residency.windows, 1);
                assert_eq!(cache.get_through_eof(1, offset(next), 4, 4), None);
            }
        }
    }

    #[test]
    fn refused_pair_keeps_one_window_and_cannot_mix_generations() {
        let mut cache = ReadCache::with_byte_limit(1, 7);
        cache.fill(1, Some(0), b"head", 3);
        cache.fill(1, Some(1), b"body", 3);
        assert_eq!(cache.stats.window_refused_fills, 1);
        assert_eq!(cache.stats.window_local_room_refusals, 1);
        assert_eq!(cache.stats.plus(cache.stats).window_local_room_refusals, 2);
        let saturated = ReadCacheStats { window_local_room_refusals: u64::MAX, ..cache.stats };
        assert_eq!(cache.stats.plus(saturated).window_local_room_refusals, u64::MAX);
        assert_eq!(cache.used_bytes(), 4);
        assert_eq!(cache.get_through_eof(1, 0, 4, 3), Some(b"head".to_vec()));
        cache.fill(1, Some(1), b"next", 4);
        assert_eq!(cache.sample().residency.windows, 1);
        assert_eq!(cache.get_through_eof(1, 0, 4, 4), None);
        assert_eq!(cache.get_through_eof(1, WINDOW_UNIT, 4, 4), Some(b"next".to_vec()));
    }

    #[test]
    fn a_replaced_window_is_not_a_second_copy() {
        let mut cache = ReadCache::new(2);
        cache.fill(1, Some(0), b"head", 1);
        cache.insert(2, b"complete", 1);
        let mixed = cache.sample();
        assert_eq!(mixed.residency.window_bytes, 4);
        assert_eq!(mixed.residency.whole_file_bytes, 8);
        cache.insert(1, b"header", 1);
        let whole = cache.sample();
        assert_eq!(whole.activity.fills, 3);
        assert_eq!(whole.residency.whole_files, 2);
        assert_eq!(whole.residency.whole_file_bytes, 14);
        assert_eq!(whole.residency.windows, 0);
        cache.clear();
        let empty = cache.sample();
        assert_eq!(empty.residency.table_bytes, 0);
        assert_eq!(empty.residency.whole_file_bytes, 0);
        assert_eq!(empty.activity.fills, 3);
    }

    #[test]
    fn rotating_files_share_no_bytes_and_recover_exact_starts() {
        assert_eq!(size_of::<[Option<WindowSummary>; WINDOW_SUMMARIES]>(), 256);
        for (files, stride) in [(5, 8), (12, 1)] {
            let mut cache = ReadCache::new(12);
            for pass in 0..2 {
                for file in 1..=files {
                    let ino = file * stride;
                    for (page, size) in [(0, 4096), (2, 8192), (4, 8192), (6, 8192)] {
                        let offset = page * WINDOW_UNIT;
                        assert_eq!(cache.repeated_window(ino, offset, size, ino),
                                   (pass == 1).then_some(page as u32));
                    }
                }
            }
            assert_eq!(cache.used_bytes(), 0);
            assert_eq!(cache.table_bytes(), 0);
            assert_eq!(cache.stats.window_history_misses, 0);
            // Only the first range in each file restores a summary.
            assert_eq!(cache.stats.window_summary_repeats, files);
            assert_eq!(cache.stats.window_summary_replacements, 0);
        }
    }

    #[test]
    fn history_samples_count_files_not_ranges_and_drop_only_live_members() {
        let mut first = ReadCache::new(1);
        let mut second = ReadCache::new(1);
        let empty = first.sample().history;
        assert_eq!(empty, ReadCacheHistory { summary_capacity: 8, refusal_capacity: 4, ..Default::default() });
        for ino in 0..32 {
            assert_eq!(first.repeated_window(ino, 0, 4096, 9), None);
            for page in [1, 2] {
                assert_eq!(second.repeated_window(ino, page * WINDOW_UNIT, 4096, 9), None);
            }
        }
        let full = ReadCacheHistory {
            detailed_files: 4, summary_files: 28, summary_slots: 1, ..empty
        };
        assert_eq!(first.sample().history, full);
        let mut total = first.sample();
        total.include(second.sample());
        assert_eq!(total.history, ReadCacheHistory {
            detailed_files: 8, summary_files: 36, summary_slots: 9, summary_capacity: 16,
            refusal_capacity: 8, ..Default::default()
        });
        assert_eq!((total.residency.table_bytes, total.residency.window_bytes), (0, 0));
        for ino in 0..28 {
            first.invalidate(ino);
            let now = first.sample().history;
            assert_eq!(now.summary_files, 27 - ino);
            assert_eq!(now.summary_slots, u64::from(ino != 27));
        }
        assert_eq!(first.repeated_window(31, 0, 4096, 9), Some(0));
        first.clear();
        assert_eq!(first.sample().history, empty);
    }

    #[test]
    fn grouped_summaries_do_not_share_ranges_or_invalidation() {
        for base in [0, u64::MAX - 63] {
            let mut cache = ReadCache::new(1);
            for i in 0..64 {
                if i != 17 {
                    assert_eq!(cache.repeated_window(base + i, WINDOW_UNIT, 4096, 7), None);
                }
            }
            assert_eq!(cache.summaries.iter().flatten().count(), 2);
            assert_eq!(cache.stats.window_summary_replacements, 0);
            cache.invalidate(base + 31);
            for i in [31, 17] {
                assert_eq!(cache.repeated_window(base + i, WINDOW_UNIT, 4096, 7), None);
            }
            assert_eq!(cache.repeated_window(base + 32, 0, 4096, 7), None);
            assert_eq!(cache.repeated_window(base + 33, WINDOW_UNIT, 8192, 7), None);
            assert_eq!(cache.repeated_window(base + 34, WINDOW_UNIT, 4096, 8), None);
            assert_eq!(cache.stats.window_summary_repeats, 0);
            for i in [0, 1, 16, 30, 35, 49, 63] {
                assert_eq!(cache.repeated_window(base + i, WINDOW_UNIT, 4096, 7), Some(1));
            }
            assert_eq!(cache.stats.window_summary_repeats, 7);
            cache.clear();
            assert_eq!(cache.repeated_window(base + 2, WINDOW_UNIT, 4096, 7), None);
        }
    }

    #[test]
    fn distinct_offsets_fit_without_header_or_cross_file_matches() {
        let mut cache = ReadCache::new(1);
        for ino in 2..34 {
            let page = 1 + (ino * 13) % 32;
            let width = if ino % 2 == 0 { 4096 } else { 65536 };
            assert_eq!(cache.repeated_window(ino, page * WINDOW_UNIT, width, 9), None);
        }
        assert_eq!(cache.sample().history.summary_files, 28);
        assert_eq!(cache.stats.window_summary_replacements, 0);
        cache.invalidate(10);
        assert_eq!(cache.sample().history.summary_files, 27);
        for ino in 2..34 {
            let page = 1 + (ino * 13) % 32;
            let width = if ino % 2 == 0 { 4096 } else { 65536 };
            let offset = if ino == 9 { 0 } else { page * WINDOW_UNIT };
            let generation = if ino == 11 { 10 } else { 9 };
            let expected = (!(9..=11).contains(&ino)).then_some(page as u32);
            assert_eq!(cache.repeated_window(ino, offset, width, generation), expected, "ino {ino}");
        }
    }

    #[test]
    fn offset_cells_preserve_bounds_and_leave_no_empty_slot() {
        let mut cache = ReadCache::new(1);
        for (ino, page) in [(0, 255), (10, 1), (6, 256), (11, 25)] {
            assert_eq!(cache.repeated_window(ino, page * WINDOW_UNIT, 4096, 7), None);
        }
        let [next, large, last, first] = cache.window_misses.map(Option::unwrap);
        let mut slot = Some(WindowSummary::save(first));
        let summary = slot.as_mut().unwrap();
        assert!(!summary.include(&large, true));
        assert!(summary.include(&last, true));
        assert!(!summary.include(&next, true));
        assert!(!summary.include(&large, true));
        for ino in [11, u64::MAX, 6] {
            assert!(WindowSummary::take(&mut slot, ino).is_none());
        }
        assert_eq!(WindowSummary::take(&mut slot, 10).unwrap().body, 1);
        assert!(WindowSummary::take(&mut slot, 10).is_none());
        assert_eq!(WindowSummary::take(&mut slot, 0).unwrap().body, 255);
        assert!(slot.is_none());
    }

    #[test]
    fn matching_headers_and_bodies_share_only_identical_histories() {
        let mut cache = ReadCache::new(32);
        for pass in 0..2 {
            for ino in 0..32 {
                let page = 2 + (ino % 2) * 2;
                if ino % 4 < 2 {
                    assert_eq!(cache.repeated_window(ino, 0, 4096, 7), (pass == 1).then_some(0));
                }
                assert_eq!(cache.repeated_window(ino, page * WINDOW_UNIT, 8192, 7),
                           (pass == 1).then_some(page as u32));
            }
            assert_eq!(cache.summaries.iter().flatten().count(), 4);
        }
        assert_eq!(cache.stats.window_summary_repeats, 32);
        assert_eq!(cache.stats.window_summary_replacements, 0);
    }

    #[test]
    fn summaries_drop_stale_or_colliding_evidence_without_false_repeats() {
        for reset in 0..6 {
            let mut cache = ReadCache::new(8);
            for ino in [1, 2, 3, 4, 5] {
                assert_eq!(cache.repeated_window(ino, WINDOW_UNIT, 4096, 1), None);
            }
            match reset {
                0 => cache.invalidate(1),
                1 => cache.clear(),
                2 => assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 4096, 2), None),
                3 => assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 8192, 1), None),
                4 => {
                    // Eight more groups force slot zero out of the table.
                    for ino in (1..=12).map(|n| n * 32) {
                        assert_eq!(cache.repeated_window(ino, WINDOW_UNIT, 4096, 1), None);
                    }
                }
                _ => {
                    cache.invalidate(9);
                    assert_eq!(cache.repeated_window(1, 0, 4096, 1), None);
                    assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 4096, 1), Some(1));
                    continue;
                }
            }
            assert_eq!(cache.repeated_window(1, WINDOW_UNIT, 4096, 1), None);
        }
    }

    #[test]
    fn summary_counts_exclude_wrong_ranges_and_survive_retirement() {
        let mut cache = ReadCache::new(1);
        for ino in 1..=13 {
            // Distinct generations prevent grouping the histories.
            assert_eq!(cache.repeated_window(ino, WINDOW_UNIT, 4096, ino), None);
        }
        assert_eq!(cache.stats.window_summary_replacements, 1);
        assert_eq!(cache.repeated_window(3, 0, 4096, 3), None);
        assert_eq!(cache.repeated_window(3, WINDOW_UNIT, 4096, 3), Some(1));
        assert_eq!(cache.repeated_window(4, WINDOW_UNIT, 4096, 10), None);
        assert_eq!(cache.repeated_window(5, WINDOW_UNIT, 8192, 5), None);
        assert_eq!(cache.stats.window_summary_repeats, 0);
        assert_eq!(cache.repeated_window(6, WINDOW_UNIT, 4096, 6), Some(1));
        assert_eq!(cache.stats.window_summary_repeats, 1);
        assert_eq!(cache.stats.window_summary_replacements, 1);
        assert_eq!((cache.stats.evictions, cache.stats.window_displacements), (0, 0));
        cache.clear();
        let combined = cache.stats.plus(cache.stats);
        assert!(combined.to_string().contains("window_summary_repeats=2 window_summary_replacements=2"));
        let full = ReadCacheStats {
            window_summary_repeats: u64::MAX,
            window_summary_replacements: u64::MAX,
            ..ReadCacheStats::default()
        };
        assert_eq!(full.plus(combined).window_summary_repeats, u64::MAX);
        assert_eq!(full.plus(combined).window_summary_replacements, u64::MAX);
    }

    #[test]
    fn interleaved_misses_do_not_share_or_resurrect_evidence() {
        let mut cache = ReadCache::new(8);
        for ino in 1..=4 {
            assert_eq!(cache.repeated_window(ino, 0, 4096, 1), None);
        }
        assert_eq!(cache.repeated_window(1, 0, 4096, 1), Some(0));
        assert_eq!(cache.repeated_window(5, 0, 4096, 1), None);
        // Five moved two into a summary, not the refreshed first inode.
        assert!(cache.window_hint(2).is_none());
        assert!(cache.window_hint(1).is_some());
        assert_eq!(cache.repeated_window(1, 0, 4096, 1), Some(0));
        assert_eq!(cache.repeated_window(2, 0, 4096, 1), Some(0));
        cache.invalidate(1);
        assert_eq!(cache.repeated_window(1, 0, 4096, 1), None);
        assert_eq!(cache.repeated_window(4, 0, 4096, 1), Some(0));
        assert_eq!(cache.repeated_window(4, WINDOW_UNIT, 4096, 1), None);
        assert_eq!(cache.repeated_window(4, 0, 4096, 1), Some(0));
        assert_eq!(cache.repeated_window(4, WINDOW_UNIT, 4096, 1), Some(1));
        assert_eq!(cache.repeated_window(4, 0, 8192, 1), None);
        assert_eq!(cache.repeated_window(4, 0, 8192, 2), None);
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(cache.table_bytes(), 0);
    }

    #[test]
    fn active_dataset_rows_combine_only_matching_live_mounts() {
        let mut report = ReadCacheReport::default();
        report.pool.activity.hits = 7; // retired
        for (key, hits) in [(1, 3), (2, 5), (1, 4)] {
            let mut mount = ReadCacheSample::default();
            mount.dataset = Some([key; 16].into());
            mount.activity.hits = hits;
            mount.residency.table_bytes = 12;
            if key == 1 {
                mount.residency.windows = 1;
                mount.residency.window_bytes = WINDOW_UNIT;
                mount.residency.zero_chance_bytes = WINDOW_UNIT;
            } else {
                mount.residency.whole_files = 1;
                mount.residency.whole_file_bytes = 123;
                mount.residency.one_chance_bytes = 123;
            }
            report.include(mount);
        }
        assert_eq!(report.pool.activity.hits, 19);
        let first = &report.by_dataset[&[1; 16]];
        let second = &report.by_dataset[&[2; 16]];
        assert_eq!((first.activity.hits, second.activity.hits), (7, 5));
        assert_eq!((first.residency.windows, first.residency.whole_files), (2, 0));
        assert_eq!((second.residency.windows, second.residency.whole_files), (0, 1));
        assert_eq!(first.residency.zero_chance_bytes, 2 * WINDOW_UNIT);
        assert_eq!(second.residency.one_chance_bytes, 123);
        assert_eq!((first.residency.table_bytes, second.residency.table_bytes), (24, 12));
        assert_eq!(report.pool.residency.table_bytes, 36);
        assert_eq!(report.by_dataset.len(), 2);
    }

    #[test]
    fn requester_credit_saturates_across_mounts_without_counting_a_donor() {
        let stats = ReadCacheStats {
            pressure_deferrals: 2,
            refusal_history_losses: 2,
            pressure_retry_failures: 3,
            sibling_grants: 1,
            sibling_grant_bytes: 4096,
            ..ReadCacheStats::default()
        };
        let prior = ReadCacheStats {
            pressure_deferrals: u64::MAX - 1,
            refusal_history_losses: u64::MAX - 1,
            pressure_retry_failures: u64::MAX - 2,
            sibling_grants: u64::MAX,
            sibling_grant_bytes: u64::MAX - 4095,
            ..ReadCacheStats::default()
        };
        let total = stats.plus(prior);
        assert_eq!(total.pressure_deferrals, u64::MAX);
        assert_eq!(total.refusal_history_losses, u64::MAX);
        assert_eq!(total.pressure_retry_failures, u64::MAX);
        assert_eq!(total.sibling_grants, u64::MAX);
        assert_eq!(total.sibling_grant_bytes, u64::MAX);
        assert_eq!(total.sibling_evictions, 0);
    }

    #[test]
    fn probe_times_stay_separate_across_mounts_and_saturate() {
        use std::time::Duration;
        let mut a = ReadCache::new(1);
        let mut b = ReadCache::new(1);
        a.record_probe_time(true, Duration::from_nanos(7));
        a.record_probe_time(false, Duration::from_nanos(19));
        b.record_probe_time(false, Duration::from_nanos(11));
        let mut pool = a.sample();
        pool.include(b.sample());
        assert_eq!(pool.activity.hit_probe_ns, 7);
        assert_eq!(pool.activity.miss_probe_ns, 30);
        b.record_probe_time(false, Duration::MAX);
        b.record_probe_time(true, Duration::from_nanos(u64::MAX - 1));
        assert_eq!(b.stats.miss_probe_ns, u64::MAX);
        let retired = b.stats.plus(a.stats);
        assert_eq!(retired.hit_probe_ns, u64::MAX);
        assert_eq!(retired.miss_probe_ns, u64::MAX);
        assert_eq!(a.stats.hit_probe_ns, 7);
        assert_eq!(a.stats.miss_probe_ns, 19);
    }

    #[test]
    fn window_activity_tracks_the_serving_copy_and_saturates_across_mounts() {
        let mut cache = ReadCache::new(1);
        cache.fill(1, Some(0), b"head", 7);
        assert_eq!(cache.get_through_eof(1, 1, 2, 7), Some(b"ea".to_vec()));
        assert_eq!(cache.get_through_eof(1, 0, 5, 7), None);
        cache.insert(1, b"header", 7);
        assert_eq!(cache.get_through_eof(1, 1, 2, 7), Some(b"ea".to_vec()));
        let mut other = ReadCache::new(0);
        other.fill(2, Some(3), b"skip", 1);
        let stats = cache.stats.plus(other.stats);
        assert_eq!((stats.hits, stats.window_hits, stats.misses), (2, 1, 1));
        assert_eq!((stats.hit_bytes, stats.window_hit_bytes), (4, 2));
        assert_eq!((stats.fills, stats.window_fills), (2, 1));
        assert_eq!((stats.fill_bytes, stats.window_fill_bytes), (10, 4));
        assert_eq!((stats.refused_fills, stats.window_refused_fills), (1, 1));
        let saturated = ReadCacheStats {
            hits: u64::MAX,
            window_hits: u64::MAX,
            ..ReadCacheStats::default()
        };
        assert_eq!(stats.plus(saturated).window_hits, u64::MAX);
    }

    #[test]
    fn page_zero_is_not_an_eof_witness() {
        let mut cache = ReadCache::new(1);
        assert_eq!(cache.repeated_window(1, 0, 4, 7), None);
        let window = cache.repeated_window(1, 0, 4, 7);
        assert_eq!(window, Some(0));
        cache.fill(1, window, b"head", 7);
        assert_eq!(cache.get_through_eof(1, 0, 4, 7), Some(b"head".to_vec()));
        assert_eq!(cache.get_through_eof(1, 0, 5, 7), None);
        assert_eq!(cache.get_through_eof(1, 4, 1, 7), None);
        assert_eq!(cache.get(1), None);
        cache.insert(1, b"header", 7);
        assert_eq!(cache.get_through_eof(1, 0, 8, 7), Some(b"header".to_vec()));
        assert_eq!(cache.used_bytes(), 6);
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
    fn evicts_unreferenced_entry_at_capacity() {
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
    fn bounded_overwrite_refreshes_occupied_windows_across_a_gap_and_revokes_fills() {
        let mut cache = ReadCache::new(1);
        grow_returning_pages(&mut cache);
        let pos = |p: u64| p * WINDOW_UNIT;
        let bytes = cache.used_bytes();
        let slot = cache.reserve_fill(1).unwrap();
        let other = cache.reserve_fill(2).unwrap();
        for (start, len) in [(0, 64 * PAGE_BYTES), (pos(67), PAGE_BYTES), (pos(128), PAGE_BYTES)] {
            cache.publish_overwrite(1, start, &vec![0xff; len]);
            assert_eq!(cache.used_bytes(), bytes);
            assert_eq!(cache.get_through_eof(1, pos(64), 1, 9), Some(vec![64]));
        }
        assert!(cache.pending_fills[slot].as_ref().unwrap().revoked);
        assert!(!cache.pending_fills[other].as_ref().unwrap().revoked);

        assert_eq!((cache.stats.window_refreshes, cache.stats.window_refresh_bytes), (0, 0));
        let mut payload = vec![0xf1; PAGE_BYTES + 2];
        payload[0] = 0xfe;
        payload[PAGE_BYTES + 1] = 0xfd;
        cache.publish_overwrite(1, pos(67) - 1, &payload);
        assert_eq!(cache.used_bytes(), bytes);
        assert_eq!(cache.stats.invalidations, 0);
        assert_eq!(cache.get_through_eof(1, pos(67) - 2, 2, 9), Some(vec![66, 0xfe]));
        assert!(cache.get_through_eof(1, pos(67), 1, 9).is_none());
        assert_eq!(cache.get_through_eof(1, pos(68), 2, 9), Some(vec![0xfd, 68]));

        cache.publish_overwrite(1, pos(68), &vec![0xab; MAX_OVERWRITE_REFRESH + 1]);
        assert_eq!(cache.stats.invalidations, 1);
        assert_eq!(cache.used_bytes(), 0);
        assert!(cache.get_through_eof(1, pos(64), 1, 9).is_none());

        assert_eq!((cache.stats.window_refreshes, cache.stats.window_refresh_bytes), (1, 2));
        let full = ReadCacheStats {
            window_refreshes: u64::MAX, window_refresh_bytes: u64::MAX - 1, ..Default::default()
        };
        let total = full.plus(cache.stats);
        assert_eq!((total.window_refreshes, total.window_refresh_bytes), (u64::MAX, u64::MAX));
    }

    #[test]
    fn bounded_punch_reuses_complete_storage_and_revokes_only_target_fills() {
        let mut cache = ReadCache::new(2);
        let original = vec![0x42; MAX_OVERWRITE_REFRESH + 2];
        cache.insert(1, &original, 0);
        cache.insert(2, b"neighbor", 0);
        let target = cache.reserve_fill(1).unwrap();
        let neighbor = cache.reserve_fill(2).unwrap();
        let ptr = cache.data[&1].bytes.as_ptr();
        let used = cache.used_bytes();
        cache.publish_punch(1, 1, MAX_OVERWRITE_REFRESH as u64, original.len() as u64);
        assert_eq!(cache.used_bytes(), used);
        assert_eq!(cache.data[&1].bytes.as_ptr(), ptr);
        assert!(cache.pending_fills[target].unwrap().revoked);
        assert!(!cache.pending_fills[neighbor].unwrap().revoked);
        let mut expected = original.clone();
        expected[1..original.len() - 1].fill(0);
        assert_eq!(cache.get_through_eof(1, 0, u32::MAX, 0), Some(expected));
        assert_eq!(cache.get_through_eof(1, original.len() as u64, 1, 0), Some(vec![]));
        assert_eq!(cache.get_range(2, 0, 8, 0).as_deref(), Some(&b"neighbor"[..]));
        assert_eq!((cache.stats.file_refreshes, cache.stats.file_refresh_bytes), (1, MAX_OVERWRITE_REFRESH as u64));
        assert_eq!(cache.stats.invalidations, 0);
    }

    #[test]
    fn bounded_punch_evicts_if_extent_or_range_is_not_proven() {
        let mut cache = ReadCache::new(1);
        let file = vec![0x42; MAX_OVERWRITE_REFRESH + 2];
        let eof = file.len() as u64;
        for (start, width, visible) in [(0, 1, eof + 1), (eof - 1, 2, eof),
                                         (0, eof - 1, eof), (u64::MAX, 1, eof)] {
            cache.insert(1, &file, 0);
            cache.publish_punch(1, start, width, visible);
            assert!(cache.get(1).is_none());
        }
        assert_eq!((cache.stats.file_refreshes, cache.stats.invalidations), (0, 4));
    }

    #[test]
    fn bounded_overwrite_refreshes_complete_copy_through_eof() {
        let mut cache = ReadCache::new(1);
        let before = vec![0x42; MAX_OVERWRITE_REFRESH + 2];
        cache.insert(1, before.clone(), 9);
        let slot = cache.reserve_fill(1).unwrap();
        let ptr = cache.data[&1].bytes.as_ptr();
        let used = cache.used_bytes();
        let payload = vec![0xab; MAX_OVERWRITE_REFRESH];
        cache.publish_overwrite(1, 2, &payload);
        assert!(cache.pending_fills[slot].as_ref().unwrap().revoked);
        assert_eq!(cache.used_bytes(), used);
        assert_eq!(cache.data[&1].bytes.as_ptr(), ptr);
        assert_eq!(cache.get_range(1, 0, 3, 10), None);
        assert_eq!(cache.get_range(1, 0, 3, 9), Some(vec![0x42, 0x42, 0xab]));
        assert_eq!(cache.get_through_eof(1, used as u64 - 2, 8, 9), Some(vec![0xab; 2]));
        assert_eq!(cache.get_through_eof(1, used as u64, 1, 9), Some(vec![]));
        assert_eq!((cache.stats.file_refreshes, cache.stats.file_refresh_bytes), (1, payload.len() as u64));
        assert_eq!((cache.stats.window_refreshes, cache.stats.invalidations), (0, 0));
        let full = ReadCacheStats {
            file_refreshes: u64::MAX, file_refresh_bytes: u64::MAX - 1, ..Default::default()
        };
        let total = full.plus(cache.stats);
        assert_eq!((total.file_refreshes, total.file_refresh_bytes), (u64::MAX, u64::MAX));

        for (start, data) in [(0, &before[..]), (used as u64 - 1, &[1, 2][..]),
                              (u64::MAX, &[1][..]), (0, &[][..])] {
            cache.insert(1, before.clone(), 9);
            cache.publish_overwrite(1, start, data);
            assert!(cache.get(1).is_none());
        }
        assert_eq!((cache.stats.file_refreshes, cache.stats.file_refresh_bytes), (1, payload.len() as u64));
        assert_eq!(cache.stats.invalidations, 4);
    }

    #[test]
    fn bounded_overwrite_updates_the_last_wide_bitmap_slot_without_changing_layout() {
        let mask = 1_u128 | (1 << 2) | (1 << 63) | (1 << 127);
        let mut bytes = vec![0x42; 4 * PAGE_BYTES];
        bytes.extend_from_slice(&mask.to_le_bytes());
        let mut entry = ReadCacheEntry {
            bytes: bytes.into_boxed_slice(), generation: 9, page: 17,
            back_pages: u16::from_be_bytes([127, 2]), layout: CopyLayout::Cluster, chances: 1,
        };
        let end = (17 + 128) * WINDOW_UNIT;
        assert_eq!(entry.refresh_cluster(end - 1, &[0x21, 0x22]), Some(1));
        assert_eq!(entry.bytes.len(), 4 * PAGE_BYTES + WIDE_BITMAP_BYTES);
        assert_eq!(entry.cluster_mask(), mask);
        assert_eq!(&entry.bytes[4 * PAGE_BYTES - 2..4 * PAGE_BYTES], &[0x42, 0x21]);
        assert_eq!(entry.back_pages, u16::from_be_bytes([127, 2]));
        assert_eq!(entry.refresh_cluster(u64::MAX, &[0x42]), None);
        assert_eq!(entry.refresh_cluster(end, &[]), None);
    }

    #[test]
    fn bounded_overwrite_refreshes_header_and_packed_body_without_touching_gaps() {
        let body_width = 2 * PAGE_BYTES;
        let mask = 0b101_u64;
        let mut bytes = vec![0x42; PAGE_BYTES + 2 * body_width];
        bytes.extend_from_slice(&mask.to_le_bytes());
        let mut entry = ReadCacheEntry {
            bytes: bytes.into_boxed_slice(), generation: 9, page: 2,
            back_pages: u16::from_be_bytes([2, 0]), layout: CopyLayout::PageAndCluster, chances: 1,
        };
        let ptr = entry.bytes.as_ptr();
        let mut payload = vec![0xc1; PAGE_BYTES + 2];
        payload[0] = 0xaa;
        payload[PAGE_BYTES + 1] = 0xbb;
        assert_eq!(entry.refresh_cluster(WINDOW_UNIT - 1, &payload), Some(2));
        assert_eq!(&entry.bytes[PAGE_BYTES - 2..PAGE_BYTES + 2], &[0x42, 0xaa, 0xbb, 0x42]);
        assert_eq!(entry.refresh_cluster(4 * WINDOW_UNIT, &[0xcc; PAGE_BYTES]), Some(0));
        assert!(entry.cluster_source(4 * WINDOW_UNIT).is_none());
        assert_eq!(entry.refresh_cluster(6 * WINDOW_UNIT + 1, &[0xdd]), Some(1));
        assert_eq!(&entry.bytes[PAGE_BYTES + body_width..PAGE_BYTES + body_width + 3], &[0x42, 0xdd, 0x42]);
        let saved = entry.bytes.clone();
        let too_wide = vec![0; MAX_OVERWRITE_REFRESH + 1];
        assert_eq!(entry.refresh_cluster(0, &too_wide), None);
        assert_eq!(entry.refresh_cluster(6 * WINDOW_UNIT, &too_wide), None);
        assert_eq!(entry.bytes, saved);
        assert_eq!(entry.bytes.as_ptr(), ptr);
        assert_eq!(entry.cluster_mask(), u128::from(mask));
        assert_eq!(entry.back_pages, u16::from_be_bytes([2, 0]));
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
    fn second_chance_preserves_reused_entries_during_churn() {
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
    fn byte_limit_evicts_oldest_unreferenced_entry() {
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
    fn reply_storage_is_used_only_for_covered_current_bytes() {
        let mut cache = ReadCache::new(1);
        cache.insert(1, b"abcd", 7);
        let unexpected = |_: &[u8]| -> usize { panic!("a miss copied into reply storage") };
        assert_eq!(cache.get_with_end(1, 0, 5, 7, false, unexpected), None);
        assert_eq!(cache.get_with_end(1, 0, 4, 8, true, unexpected), None);
        let mut reply = [0xab; 8];
        let used = cache.get_with_end(1, 2, 8, 7, true, |bytes| {
            reply[..bytes.len()].copy_from_slice(bytes);
            bytes.len()
        });
        cache.invalidate(1);
        assert_eq!(used, Some(2));
        assert_eq!(reply, [b'c', b'd', 0xab, 0xab, 0xab, 0xab, 0xab, 0xab]);
        assert_eq!(cache.get_with_end(1, 0, 4, 7, true, unexpected), None);
        assert_eq!((cache.stats.hits, cache.stats.hit_bytes, cache.stats.misses), (1, 2, 3));
        assert_eq!(cache.stats.miss_requested_bytes, 13);
    }

    #[test]
    fn miss_requested_bytes_counts_probe_width_and_saturates_across_mounts() {
        let mut a = ReadCache::new(0);
        let mut b = ReadCache::new(0);
        for size in [0, 4096, 131072] {
            assert_eq!(a.get_range(1, 0, size, 0), None);
        }
        assert_eq!((a.stats.misses, a.stats.miss_requested_bytes), (3, 135168));
        assert_eq!(b.get_range(2, 0, 8192, 0), None);
        let mut pool = a.sample();
        pool.include(b.sample());
        assert_eq!((pool.activity.misses, pool.activity.miss_requested_bytes), (4, 143360));
        b.stats.miss_requested_bytes = u64::MAX - 1;
        assert_eq!(b.get_range(2, 0, 8192, 0), None);
        assert_eq!(b.stats.miss_requested_bytes, u64::MAX);
        assert_eq!(a.stats.plus(b.stats).miss_requested_bytes, u64::MAX);
    }

    #[test]
    fn get_range_full_hit() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"hello world".to_vec(), 0);
        assert_eq!(cache.get_range(1, 0, 5, 0), Some(b"hello".to_vec()));
        assert_eq!(cache.get_range(1, 6, 5, 0), Some(b"world".to_vec()));
    }

    #[test]
    fn only_a_current_nonempty_range_hit_earns_a_second_chance() {
        let mut cache = ReadCache::with_byte_limit(3, 8);
        cache.insert(1, b"even", 4);
        cache.insert(2, b"odd!", 4);
        assert_eq!(cache.get_range(1, 0, 4, 5), None);
        assert_eq!(cache.get_range(1, 3, 2, 4), None);
        assert_eq!(cache.get_range(1, 4, 0, 4), Some(vec![]));
        assert_eq!(cache.get_range(2, 1, 3, 4), Some(b"dd!".to_vec()));
        cache.insert(3, b"next", 4);
        assert_eq!(cache.get_range(1, 0, 4, 4), None);
        cache.insert(4, b"last", 4);
        assert!(cache.data.contains_key(&2));
        assert!(!cache.data.contains_key(&3));
        cache.insert(5, b"tail", 4);
        assert_eq!(cache.get_range(2, 0, 4, 4), None);
        assert_eq!(cache.used_bytes(), 8);
    }

    #[test]
    fn window_entry_counts_include_live_mounts_without_counting_whole_files() {
        let mut a = ReadCache::new(4);
        a.insert(1, b"complete", 1);
        a.fill(2, Some(0), b"head", 2);
        a.fill(3, Some(0), b"head", 3);
        a.fill(3, Some(7), b"body", 3);
        let mut b = interior_cycle([7, 9, 11], 12288);
        let mut total = a.sample();
        total.include(b.sample());
        let now = total.residency;
        assert_eq!(now.whole_files, 1);
        assert_eq!(now.one_window_entries, 1);
        assert_eq!(now.two_window_entries, 1);
        assert_eq!(now.three_window_entries, 1);
        assert_eq!(now.windows, 6);
        assert_eq!(now.window_bytes, 12288 + 12);
        b.invalidate(1);
        let mut remaining = a.sample();
        remaining.include(b.sample());
        assert_eq!(remaining.residency.three_window_entries, 0);
        assert_eq!(remaining.residency.windows, 3);
        assert_eq!(remaining.residency.window_bytes, 12);
        assert_eq!(remaining.activity.window_fills, total.activity.window_fills);
    }

    #[test]
    fn large_window_samples_exclude_whole_files_small_windows_and_bitmap_bytes() {
        let mut first = ReadCache::new(4);
        first.insert(1, [1; PAGE_BYTES + 1], 9);
        first.fill(2, Some(1), &[2; PAGE_BYTES], 9);
        first.fill(3, Some(1), &[3; PAGE_BYTES + 1], 9);
        for page in [2, 4] {
            first.fill(4, Some(page), &[4; 8192], 9);
        }
        let mut second = ReadCache::new(2);
        for _ in 0..2 {
            for page in [0_u32, 4, 8, 12] {
                if let Some(window) = second.repeated_window(1, u64::from(page) * WINDOW_UNIT, 16384, 9) {
                    second.fill(1, Some(window), &[5; 16384], 9);
                }
            }
        }
        let mut report = ReadCacheReport::default();
        report.include(first.sample());
        report.include(second.sample());
        let now = report.pool.residency;
        assert_eq!((now.windows, now.large_windows), (8, 7));
        assert_eq!(now.large_window_bytes, 4097 + 2 * 8192 + 4 * 16384);
        assert_eq!(now.window_bytes - now.large_window_bytes, WINDOW_UNIT);
        assert!(now.to_string().contains("large_windows=7 large_window_bytes=86017"));
        second.invalidate(1);
        let mut remaining = ReadCacheReport::default();
        remaining.include(first.sample());
        remaining.include(second.sample());
        assert_eq!(remaining.pool.residency.large_windows, 3);
        assert_eq!(remaining.pool.residency.large_window_bytes, 4097 + 2 * 8192);
    }

    #[test]
    fn chance_samples_partition_payload_across_mounts_without_aging() {
        let mut a = ReadCache::new(3);
        let mut b = ReadCache::new(1);
        a.insert(1, b"a", 1);
        a.insert(2, b"bb", 1);
        a.get(2).unwrap();
        b.fill(1, Some(0), b"head", 2);
        b.fill(1, Some(9), b"tail", 2);
        for _ in 0..2 {
            b.get_through_eof(1, 0, 4, 2).unwrap();
        }
        for _ in 0..2 {
            let mut total = a.sample();
            total.include(b.sample());
            let now = total.residency;
            assert_eq!(now.zero_chance_bytes, 1);
            assert_eq!(now.one_chance_bytes, 2);
            assert_eq!(now.two_chance_bytes, 8);
            assert_eq!(now.whole_file_bytes + now.window_bytes, 11);
        }
        b.invalidate(1);
        assert_eq!(b.sample().residency.two_chance_bytes, 0);
    }

    #[test]
    fn complete_zero_uses_one_slot_and_no_payload_charge() {
        let governor = Governor::mounted_read_cache();
        let partition = [1; 16].into();
        let mut cache = ReadCache::new(2);
        assert!(cache.set_budget(governor.clone(), partition));
        let len = PAGE_BYTES + 1;
        let mut bytes = vec![0; len];
        cache.fill(1, None, &bytes, 7);
        assert_eq!(cache.get(1), Some(bytes.as_slice()));
        assert_eq!(cache.get_through_eof(1, len as u64 - 2, 4, 7), Some(vec![0, 0]));
        assert_eq!(cache.get_through_eof(1, len as u64, 4, 7), Some(vec![]));
        assert_eq!(cache.get_range(1, len as u64 - 2, 4, 7), None);
        assert_eq!(cache.get_range(1, 0, 1, 8), None);
        assert_eq!(cache.stats.window_hits, 0);
        assert_eq!(cache.sample().residency.zero_file_logical_bytes, len as u64);
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(governor.total_used(), cache.table_bytes() as u64);
        bytes[len - 1] = 1;
        cache.fill(2, None, &bytes, 7);
        assert_eq!(cache.get(2), Some(bytes.as_slice()));
        assert_eq!(cache.used_bytes(), len);
        assert_eq!(cache.try_insert_zero(3, &WHOLE_FILE_ZEROS[..len], 7), None);
        assert_eq!(cache.data.len(), 2);
        assert_eq!(governor.total_used(), (cache.table_bytes() + len) as u64);
        cache.invalidate(1);
        assert_eq!(cache.stats.invalidations, 1);
        assert_eq!(cache.stats.invalidated_bytes, 0);
        assert_eq!(cache.sample().residency.zero_files, 0);
        cache.clear();
        assert_eq!(governor.total_used(), 0);
    }

    #[test]
    fn bounded_zero_overwrite_preserves_charge_eof_and_revokes_fills() {
        let mut cache = ReadCache::mounted();
        let governor = Governor::mounted_read_cache();
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        let data = &WHOLE_FILE_ZEROS[..2 * MAX_OVERWRITE_REFRESH];
        cache.fill(1, None, data, LIVE_HISTORY_TAG);
        let charge = governor.total_used();
        let cache = Mutex::new(cache);
        let pending = FillTicket::reserve(&cache, 1).unwrap();
        let other = FillTicket::reserve(&cache, 2).unwrap();
        cache.lock().unwrap().publish_overwrite(1, MAX_OVERWRITE_REFRESH as u64,
                                               &data[..MAX_OVERWRITE_REFRESH]);
        pending.install(None, &vec![1; data.len()]);
        {
            let mut cache = cache.lock().unwrap();
            assert_eq!(cache.get(1), Some(data));
            assert_eq!(cache.stats.fill_tickets_revoked, 1);
            assert_eq!(cache.stats.fills, 1);
            assert_eq!(cache.stats.invalidations, 0);
            assert_eq!(cache.stats.file_refreshes + cache.stats.window_refreshes, 0);
            assert_eq!(governor.total_used(), charge);
        }
        other.install(None, data);
        let mut cache = cache.into_inner().unwrap();
        assert_eq!(cache.get(2), Some(data));
        for (start, width) in [(0, 0), (0, MAX_OVERWRITE_REFRESH + 1),
                               (data.len() as u64 - 1, 2), (u64::MAX, 1)] {
            cache.fill(1, None, data, LIVE_HISTORY_TAG);
            cache.publish_overwrite(1, start, &data[..width]);
            assert_eq!(cache.get(1), None, "start={start} width={width}");
        }
    }

    #[test]
    fn complete_zero_is_evicted_on_overwrite_punch_and_generation_clear() {
        let mut cache = ReadCache::mounted();
        assert!(cache.set_budget(Governor::mounted_read_cache(), [1; 16].into()));
        let data = &WHOLE_FILE_ZEROS[..PAGE_BYTES];
        cache.fill(1, None, data, LIVE_HISTORY_TAG);
        let cache = Mutex::new(cache);
        let pending = FillTicket::reserve(&cache, 1).unwrap();
        cache.lock().unwrap().publish_overwrite(1, 7, b"\0\0\0\x01");
        pending.install(None, data);
        let mut cache = cache.into_inner().unwrap();
        assert_eq!(cache.get(1), None);
        assert_eq!(cache.stats.fill_tickets_revoked, 1);
        assert_eq!(cache.stats.fills, 1);
        cache.fill(2, None, data, 7);
        cache.publish_punch(2, 0, 10, PAGE_BYTES as u64);
        assert_eq!(cache.get(2), None);
        cache.fill(3, None, data, 7);
        cache.clear();
        assert_eq!(cache.get(3), None);
        assert_eq!(cache.stats.invalidations, 3);
        assert_eq!(cache.stats.invalidated_bytes, 0);
    }

    fn hot_mounted_set() -> (ReadCache, Governor) {
        let governor = Governor::mounted_read_cache();
        let mut cache = ReadCache::new(4);
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        for ino in 1..=4 {
            cache.insert(ino, b"hot", 7);
            for _ in 0..2 {
                assert!(cache.get(ino).is_some());
            }
        }
        (cache, governor)
    }

    fn displaced_files() -> (ReadCache, Governor) {
        let governor = Governor::mounted_read_cache();
        let mut cache = ReadCache::mounted();
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        for ino in 1..=512 {
            cache.insert(ino, b"old", 7);
        }
        assert_eq!(cache.data.len(), 256);
        assert_eq!(cache.stats.evictions, 256);
        (cache, governor)
    }

    #[test]
    fn a_partial_turn_does_not_buy_slots_on_the_switch_back() {
        let governor = Governor::mounted_read_cache();
        let mut cache = ReadCache::mounted();
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        for ino in 1..=511 {
            cache.insert(ino, b"old", 7);
        }
        let before = governor.total_used();
        cache.insert(1, b"new", 7);
        assert_eq!(cache.data.len(), 256);
        assert_eq!(governor.total_used(), before);
        assert_eq!((cache.stats.slot_expansions, cache.stats.slot_fallbacks), (0, 0));
        cache.insert(2, b"new", 7);
        assert_eq!(cache.data.len(), 257);
        assert!(governor.total_used() > before);
    }

    #[test]
    fn each_cold_return_buys_one_slot_and_charges_the_tables() {
        let (mut cache, governor) = displaced_files();
        for ino in 1..=256 {
            cache.insert(ino, b"new", 8);
            assert_eq!(cache.data.len(), 256 + ino as usize);
            assert_eq!(cache.order.len(), cache.data.len());
            assert_eq!(governor.total_used(), (cache.current_bytes + cache.table_bytes()) as u64);
        }
        assert_eq!(cache.stats.evictions, 256);
        assert_eq!(cache.get_range(1, 0, 3, 8), Some(b"new".to_vec()));
        cache.insert(513, b"old", 7);
        assert_eq!(cache.data.len(), 512);
        assert_eq!((cache.stats.slot_expansions, cache.stats.slot_fallbacks), (256, 0));
        cache.invalidate(1);
        cache.insert(514, b"old", 7);
        assert_eq!(cache.data.len(), 511);
        cache.clear();
        assert_eq!(cache.entry_limit(), 256);
        assert_eq!(governor.total_used(), 0);
    }

    #[test]
    fn a_long_rotation_grows_only_on_return_and_stops_at_the_ceiling() {
        let governor = Governor::mounted_read_cache();
        let mut cache = ReadCache::mounted();
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        // Both end groups are partial. One scan has no evidence of reuse.
        for ino in 63..1087 {
            cache.insert(ino, b"old", 7);
        }
        assert_eq!((cache.data.len(), cache.stats.slot_expansions), (256, 0));
        assert_eq!(cache.stats.evictions, 768);
        for ino in 63..831 {
            cache.insert(ino, b"new", 8);
        }
        assert_eq!((cache.data.len(), cache.stats.slot_expansions), (1024, 768));
        assert_eq!(cache.stats.evictions, 768);
        assert_eq!(governor.total_used(), (cache.current_bytes + cache.table_bytes()) as u64);
        // A fresh victim can return immediately but cannot buy slot 1,025.
        cache.insert(1087, b"new", 8);
        cache.insert(831, b"new", 8);
        assert_eq!((cache.data.len(), cache.stats.slot_expansions), (1024, 768));
        assert_eq!((cache.stats.evictions, cache.stats.slot_fallbacks), (770, 0));
        cache.clear();
        assert_eq!(governor.total_used(), 0);
    }

    #[test]
    fn return_evidence_is_exact_and_lost_on_invalidation_or_reset() {
        let mut history = FileReturns::default();
        history.remember(0);
        history.remember(1024);
        assert!(history.take(0));
        assert!(!history.take(0));
        assert!(history.take(1024));
        assert!(!history.take(1024));
        let (mut cache, _) = displaced_files();
        cache.invalidate(1);
        cache.insert(1, b"new", 9);
        assert_eq!(cache.data.len(), 256);
        cache.fill(2, Some(0), b"new", 8);
        assert_eq!(cache.data.len(), 256);
        cache.clear();
        for ino in 1000..1256 {
            cache.insert(ino, b"old", 9);
        }
        cache.insert(3, b"new", 9);
        assert_eq!(cache.data.len(), 256);
    }

    #[test]
    fn no_spare_credit_falls_back_to_replacement_without_donations() {
        let (mut cache, governor) = displaced_files();
        let home = governor.partition_limit([1; 16].into(), BudgetCategory::DataCache);
        let charge = governor.total_used();
        governor.admit_for_partition([2; 16].into(), BudgetCategory::DataCache, home).unwrap();
        governor.admit_for_partition([3; 16].into(), BudgetCategory::DataCache, home - charge).unwrap();
        cache.insert(1, b"new", 8);
        assert_eq!(cache.data.len(), 256);
        assert_eq!(cache.stats.evictions, 257);
        assert_eq!(cache.stats.sibling_evictions, 0);
        assert_eq!((cache.stats.slot_expansions, cache.stats.slot_fallbacks), (0, 1));
        assert_eq!(cache.stats.refused_fills, 0);
        assert_eq!((cache.stats.pressure_deferrals, cache.stats.pressure_retry_failures), (0, 0));
        assert_eq!(governor.total_used(), 2 * home);
        assert_eq!(cache.get_range(1, 0, 3, 8), Some(b"new".to_vec()));
    }

    #[test]
    fn paired_returns_reuse_empty_groups_and_keep_recent_victims() {
        let mut history = FileReturns::default();
        assert_eq!(std::mem::size_of_val(&history.pairs), 16 * size_of::<(u64, u64)>());
        for ino in [0, 1024, 1, 1025, 2] {
            assert_eq!(history.remember(ino), 0);
        }
        // Group zero is now more recent. A third live group displaces
        // the two pending identities in the other slot.
        assert_eq!(history.remember(2048), 2);
        assert!(!history.take(1024));
        assert!(history.take(2048));
        assert_eq!(history.remember(3072), 0);
        for ino in [2, 1, 0, 3072] {
            assert!(history.take(ino));
            assert!(!history.take(ino));
        }
    }

    #[test]
    fn sparse_rotation_keeps_both_groups_but_invalidation_cancels_one_return() {
        let mut cache = ReadCache::mounted();
        assert!(cache.set_budget(Governor::mounted_read_cache(), [1; 16].into()));
        for base in [0, 1024, 2048] {
            for ino in base..base + 256 {
                cache.insert(ino, b"old", 7);
            }
        }
        assert_eq!((cache.stats.evictions, cache.stats.file_history_losses), (512, 0));
        cache.invalidate(1);
        for ino in (0..256).chain(1024..1280) {
            if ino != 1 {
                cache.insert(ino, b"new", 8);
            }
        }
        assert_eq!((cache.stats.slot_expansions, cache.data.len()), (511, 767));
        cache.insert(1, b"new", 9);
        assert_eq!((cache.stats.slot_expansions, cache.data.len()), (511, 767));
    }

    #[test]
    fn file_history_losses_count_only_remaining_identities_on_collision() {
        let mut history = FileReturns::default();
        for ino in 0..64 {
            assert_eq!(history.remember(ino), 0);
        }
        assert_eq!(history.remember(0), 0);
        assert!(history.take(63));
        assert_eq!(history.remember(1024), 0);
        assert_eq!(history.remember(2048), 63);
        assert!(history.take(1024));
        assert_eq!(history.remember(0), 0);

        let (mut cache, _) = displaced_files();
        assert_eq!(cache.stats.file_history_losses, 0);
        cache.invalidate(1);
        // After 512 joins group zero's pair, 1024 needs a third tag.
        // Group zero's only pending identities are now 2..=63.
        for ino in 1024..=1280 {
            cache.insert(ino, b"new", 7);
        }
        assert_eq!(cache.stats.file_history_losses, 62);
        cache.clear();
        let combined = cache.stats.plus(cache.stats);
        assert!(combined.to_string().contains(" file_history_losses=124"));
        assert_eq!(combined.file_history_losses, 124);
        let (mut cache, _) = displaced_files();
        cache.stats.file_history_losses = u64::MAX - 1;
        for ino in 1024..=1280 {
            cache.insert(ino, b"new", 7);
        }
        assert_eq!(cache.stats.file_history_losses, u64::MAX);
        assert_eq!(cache.stats.plus(combined).file_history_losses, u64::MAX);
    }

    #[test]
    fn slot_activity_tracks_fallback_independently_of_fill_and_saturates() {
        let (mut cache, _) = displaced_files();
        cache.insert(1, b"new", 7);
        cache.max_bytes = cache.current_bytes + cache.table_bytes();
        cache.insert(2, b"new", 7);
        assert_eq!(cache.stats.refused_fills, 0);
        assert_eq!(cache.stats.fills, 514);
        cache.clear();
        let combined = cache.stats.plus(cache.stats);
        assert!(combined.to_string().contains(" slot_expansions=2 slot_fallbacks=2"));

        let (mut cache, _) = displaced_files();
        cache.stats.slot_expansions = u64::MAX;
        cache.stats.slot_fallbacks = u64::MAX;
        cache.insert(1, b"new", 7);
        cache.max_bytes = cache.current_bytes + cache.table_bytes();
        cache.insert(2, b"new", 7);
        let total = cache.stats.plus(combined);
        assert_eq!((total.slot_expansions, total.slot_fallbacks), (u64::MAX, u64::MAX));
    }

    #[test]
    fn byte_pressure_limits_scan_to_resident_count_including_table_growth() {
        let (mut cache, governor) = hot_mounted_set();
        cache.bound = 16;
        let tables = cache.prepare_tables(5).unwrap().bytes;
        cache.max_bytes = tables + cache.current_bytes + 1;
        let charge = governor.total_used();
        for ino in 5..=24 {
            cache.insert(ino, b"new", 7);
            assert_eq!(governor.total_used(), charge);
            assert_eq!(cache.order, [1, 2, 3, 4]);
        }
        assert_eq!(cache.stats.scan_bypasses, 20);
        cache.insert(9, b"new", 7);
        assert_eq!(cache.order, [2, 3, 4, 9]);
        assert_eq!(cache.stats.evictions, 1);
        assert_eq!(cache.hot_scan.mode, ScanMode::Idle);
        assert_eq!(governor.total_used(), (tables + 12) as u64);
    }

    fn mixed_byte_set() -> (ReadCache, Governor) {
        let governor = Governor::mounted_read_cache();
        let mut cache = ReadCache::new(16);
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        // Six files leave room in both paid tables after their growth.
        for ino in 1..=6 {
            cache.insert(ino, b"hot", 7);
            if ino < 6 {
                for _ in 0..2 {
                    assert!(cache.get(ino).is_some());
                }
            }
        }
        assert_eq!(cache.prepare_tables(7).unwrap().bytes, cache.table_bytes());
        cache.max_bytes = cache.current_bytes + cache.table_bytes();
        (cache, governor)
    }

    #[test]
    fn mixed_byte_scan_keeps_warm_files_but_allows_the_new_set_to_return() {
        let (mut cache, governor) = mixed_byte_set();
        let charge = governor.total_used();
        for ino in 7..=12 {
            cache.insert(ino, b"new", 7);
        }
        assert_eq!(cache.stats.scan_bypasses, 4);
        assert_eq!(cache.stats.evictions, 2);
        for ino in 1..=5 {
            assert_eq!(cache.get(ino).unwrap(), b"hot");
        }
        for ino in 7..=12 {
            if cache.get(ino).is_none() {
                cache.insert(ino, b"new", 7);
            }
        }
        assert_eq!(cache.stats.scan_bypasses, 4);
        assert!((7..=12).all(|ino| cache.get(ino).is_some()));
        assert_eq!(governor.total_used(), charge);
    }

    #[test]
    fn smaller_tail_scan_spends_bytes_and_admits_remembered_repeats() {
        let mut scan = HotScan { mode: ScanMode::SmallerTail { bytes_left: 9, width: 4, tail_max: 2 },
            ..HotScan::default() };
        assert!(scan.bypass(1, 7, 3));
        assert!(scan.bypass(2, 7, 4));
        assert!(!scan.bypass(1, 7, 3));
        assert!(!scan.bypass(2, 7, 4));
        assert!(!scan.bypass(3, 7, 2));
        assert!(!scan.bypass(3, 7, 5));
        assert!(!scan.bypass(3, 7, 3));
        assert_eq!(scan.mode, ScanMode::SmallerTail { bytes_left: 2, width: 4, tail_max: 2 });
        assert!(scan.exhausted_smaller_tail_return(2, 7, 4));
        assert!(!scan.exhausted_smaller_tail_return(1, 7, 3));
    }

    #[test]
    fn smaller_tail_scan_leaves_hot_entries_and_allows_larger_fills() {
        let governor = Governor::mounted_read_cache();
        let mut cache = ReadCache::new(16);
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        for ino in 1..=4 {
            cache.insert(ino, b"hot!", 7);
            for _ in 0..2 {
                assert!(cache.get(ino).is_some());
            }
        }
        for ino in 5..=6 {
            cache.insert(ino, b"ab", 7);
        }
        assert_eq!(cache.prepare_tables(7).unwrap().bytes, cache.table_bytes());
        cache.max_bytes = cache.current_bytes + cache.table_bytes();
        let charge = governor.total_used();
        assert_eq!(cache.scan_mode(Some(4)), ScanMode::SmallerTail { bytes_left: 20, width: 4, tail_max: 2 });
        assert_eq!(cache.scan_mode(Some(3)), cache.scan_mode(Some(4)));
        assert_eq!(cache.scan_mode(Some(2)), ScanMode::Mixed(0));
        assert_eq!(cache.scan_mode(Some(8)), ScanMode::Mixed(0));
        cache.data.get_mut(&5).unwrap().layout = CopyLayout::Window;
        assert_eq!(cache.scan_mode(Some(4)), ScanMode::Mixed(0));
        cache.data.get_mut(&5).unwrap().layout = CopyLayout::Complete;
        for ino in 7..=11 {
            cache.insert(ino, b"new!", 7);
        }
        assert_eq!(cache.stats.scan_bypasses, 5);
        assert_eq!(cache.stats.evictions, 0);
        assert!((1..=4).all(|ino| cache.get(ino).is_some()));
        cache.insert(12, b"new!", 7);
        assert_eq!(cache.stats.evictions, 2);
        assert_eq!(governor.total_used(), charge);
    }

    #[test]
    fn smaller_tail_scan_spends_one_allowance_across_incoming_widths() {
        let governor = Governor::mounted_read_cache();
        let mut cache = ReadCache::new(16);
        assert!(cache.set_budget(governor.clone(), [1; 16].into()));
        for ino in 1..=4 {
            cache.insert(ino, b"hot!", 7);
            for _ in 0..2 {
                assert!(cache.get(ino).is_some());
            }
        }
        for ino in 5..=6 {
            cache.insert(ino, b"ab", 7);
        }
        cache.max_bytes = cache.current_bytes + cache.table_bytes();
        let charge = governor.total_used();
        for ino in 7..=11 {
            let data = if ino % 2 == 0 { &b"wide"[..] } else { &b"narrow"[..3] };
            cache.insert(ino, data, 7);
        }
        assert_eq!(cache.stats.scan_bypasses, 5);
        assert_eq!(cache.stats.evictions, 0);
        assert_eq!(cache.hot_scan.mode, ScanMode::SmallerTail { bytes_left: 3, width: 4, tail_max: 2 });
        assert_eq!(governor.total_used(), charge);
        cache.insert(7, b"nar", 7); // Exact repeat takes the ordinary funding path.
        assert_eq!(cache.get(7), Some(&b"nar"[..]));
        assert_eq!(cache.stats.scan_bypasses, 5);
        assert_eq!(cache.hot_scan.mode, ScanMode::Idle);
    }

    #[test]
    fn remembered_return_after_exhaustion_hands_off_without_evicting_new_fills() {
        for (repeat, headroom) in [(true, 0), (true, 2), (false, 0)] {
            let governor = Governor::mounted_read_cache();
            let mut cache = ReadCache::new(16);
            assert!(cache.set_budget(governor.clone(), [1; 16].into()));
            for ino in 1..=4 {
                cache.insert(ino, b"hot!", 7);
                for _ in 0..2 {
                    assert!(cache.get(ino).is_some());
                }
            }
            for ino in 5..=6 {
                cache.insert(ino, b"ab", 7);
            }
            assert_eq!(cache.prepare_tables(7).unwrap().bytes, cache.table_bytes());
            cache.max_bytes = cache.current_bytes + cache.table_bytes() + headroom;
            let charge = governor.total_used();
            for ino in 7..=11 {
                cache.insert(ino, b"new!", 7);
            }
            let first = if repeat { 7 } else { 12 };
            cache.insert(first, b"new!", 7);
            if headroom == 0 {
                assert_eq!(cache.order, [1, 2, 3, 4, first]);
                assert_eq!(cache.stats.evictions, 2);
            } else {
                assert_eq!(cache.order, [6, 1, 2, 3, 4, first]);
                assert_eq!(cache.stats.evictions, 1);
                assert_eq!(governor.total_used(), charge + headroom as u64);
            }
            assert_eq!(cache.data[&1].chances, u8::from(!repeat));
            for ino in 8..=11 {
                cache.insert(ino, b"new!", 7);
            }
            assert_eq!(cache.data.contains_key(&first), repeat);
            assert_eq!(governor.total_used(), charge);
        }
    }

    #[test]
    fn mixed_byte_scan_leaves_other_sizes_and_window_layouts_to_the_clock() {
        let (mut cache, _) = mixed_byte_set();
        cache.insert(7, b"new", 7);
        assert_eq!(cache.stats.scan_bypasses, 1);
        cache.insert(8, b"longer", 7);
        assert_eq!(cache.stats.scan_bypasses, 1);
        assert_eq!(cache.stats.evictions, 2);
        assert_eq!(cache.hot_scan.mode, ScanMode::Idle);

        let (mut cache, _) = mixed_byte_set();
        cache.data.get_mut(&1).unwrap().layout = CopyLayout::Window;
        cache.insert(7, b"new", 7);
        assert_eq!(cache.stats.scan_bypasses, 0);
        assert_eq!(cache.stats.evictions, 1);
    }

    #[test]
    fn small_admission_ends_byte_scan_but_oversize_is_not_a_bypass() {
        let (mut cache, _) = hot_mounted_set();
        cache.bound = 16;
        let tables = cache.prepare_tables(5).unwrap().bytes;
        cache.max_bytes = tables + cache.current_bytes + 1;
        cache.insert(5, b"new", 7);
        cache.insert(6, &[0; 14], 7);
        assert_eq!((cache.stats.refused_fills, cache.stats.scan_bypasses), (2, 1));
        cache.insert(7, b"x", 7);
        assert_eq!(cache.order, [1, 2, 3, 4, 7]);
        assert_eq!(cache.hot_scan.mode, ScanMode::Idle);
        cache.insert(8, b"y", 7);
        assert_eq!(cache.stats.scan_bypasses, 1);
        assert!(cache.get(8).is_some());
    }

    #[test]
    fn hot_runs_survive_a_scan_while_cold_slots_turn_over_twice() {
        for interleaved in [false, true] {
            let governor = Governor::mounted_read_cache();
            let mut cache = ReadCache::new(32);
            assert!(cache.set_budget(governor.clone(), [1; 16].into()));
            let hot = |ino: u64| if interleaved { ino % 8 != 7 } else { ino < 28 };
            for ino in 0..32 {
                cache.insert(ino, b"old", 7);
                if hot(ino) {
                    cache.get(ino).unwrap();
                    cache.get(ino).unwrap();
                }
            }
            let charge = governor.total_used();
            for ino in 32..64 {
                cache.insert(ino, b"new", 7);
            }
            assert_eq!(cache.stats.scan_bypasses, 24);
            assert_eq!(cache.stats.evictions, 8);
            assert_eq!(governor.total_used(), charge);
            for ino in 0..32 {
                assert_eq!(cache.data.contains_key(&ino), hot(ino));
                if hot(ino) {
                    cache.get(ino).unwrap();
                }
            }
            for ino in 32..64 {
                cache.insert(ino, b"new", 7);
            }
            // Neither layout needs a refill on first reuse of the new set.
            assert!(cache.order.iter().copied().eq(32..64));
            for ino in 32..64 {
                assert!(cache.get(ino).is_some());
            }
            assert_eq!(cache.stats.scan_bypasses, 24);
            assert!((32..64).all(|ino| cache.data.contains_key(&ino)));
            assert_eq!(governor.total_used(), charge);
        }
    }

    #[test]
    fn aged_survivors_stay_ahead_of_new_fills_without_changing_charges() {
        let (mut cache, governor) = hot_mounted_set();
        let charge = governor.total_used();
        for ino in 1..=4 {
            cache.data.get_mut(&ino).unwrap().chances = (ino % 2) as u8;
        }
        cache.insert(5, b"new", 7);
        assert_eq!(cache.order, [3, 4, 1, 5]);
        cache.insert(6, b"new", 7);
        assert_eq!(cache.order, [1, 3, 5, 6]);
        assert_eq!(cache.recent_fills, 2);
        assert_eq!(cache.sample().residency.zero_chance_bytes, 12);
        assert_eq!(governor.total_used(), charge);
        cache.invalidate(5);
        assert_eq!(cache.recent_fills, 0);
        assert_eq!(cache.order, [1, 3, 6]);
        cache.insert(7, b"new", 7);
        cache.insert(8, b"new", 7);
        assert_eq!(cache.recent_fills, 1);
        cache.clear();
        assert_eq!(cache.recent_fills, 0);
        assert_eq!(governor.total_used(), 0);
    }

    #[test]
    fn multiple_victims_keep_the_priced_order_across_a_recent_tail() {
        let (mut cache, governor) = hot_mounted_set();
        cache.data.get_mut(&1).unwrap().chances = 0;
        cache.insert(5, b"new", 7);
        assert_eq!(cache.recent_fills, 1);
        cache.max_bytes = cache.current_bytes + cache.table_bytes();
        cache.insert(6, b"larger", 7);
        assert_eq!(cache.stats.scan_bypasses, 1);
        assert_eq!(cache.recent_fills, 1);
        cache.insert(6, b"larger", 7);
        assert_eq!(cache.order, [3, 4, 6]);
        assert_eq!(cache.stats.evicted_bytes, 9);
        assert_eq!(cache.recent_fills, 0);
        assert_eq!(governor.total_used(), cache.max_bytes as u64);
    }

    #[test]
    fn mixed_scan_needs_a_longer_hot_head_and_cannot_renew_on_hits() {
        let (mut cache, _) = hot_mounted_set();
        for (chances, expected) in [([0, 2, 2, 2], 0), ([2, 0, 0, 0], 0),
                                    ([2, 2, 0, 0], 0), ([2, 2, 2, 1], 0), ([2, 2, 2, 0], 2)] {
            for (ino, count) in (1..=4).zip(chances) {
                cache.data.get_mut(&ino).unwrap().chances = count;
            }
            assert_eq!(cache.scan_mode(None), ScanMode::Mixed(expected));
        }
        cache.insert(5, b"new", 7);
        cache.get(4).unwrap();
        cache.get(4).unwrap();
        cache.insert(6, b"new", 7);
        cache.insert(7, b"new", 7);
        assert_eq!(cache.stats.scan_bypasses, 2);
        assert!(cache.data.contains_key(&7));
    }

    #[test]
    fn hot_set_survives_one_scan_then_yields_without_new_credit() {
        let (mut cache, governor) = hot_mounted_set();
        let charge = governor.total_used();
        for ino in 5..=8 {
            cache.insert(ino, b"new", 7);
            assert_eq!(cache.order, [1, 2, 3, 4]);
            assert_eq!(cache.sample().residency.two_chance_bytes, 12);
            assert_eq!(governor.total_used(), charge);
            assert!(cache.denied.find(ino).is_none());
        }
        assert_eq!((cache.stats.refused_fills, cache.stats.evictions), (4, 0));
        for ino in 5..=8 {
            cache.insert(ino, b"new", 7);
        }
        assert_eq!(cache.order, [5, 6, 7, 8]);
        assert_eq!((cache.stats.refused_fills, cache.stats.evictions), (4, 4));
        assert_eq!(governor.total_used(), charge);
    }

    #[test]
    fn sparse_one_pass_churn_preserves_hot_files_but_cannot_pin_them() {
        let (mut cache, governor) = hot_mounted_set();
        let charge = governor.total_used();
        let sparse = |i| 64 * (i as u64 + 1);
        // Overwrite recent groups and roll the epoch. No first appearance
        // may spend a chance or fund a sibling, including across rollover.
        for i in 0..MAX_MOUNT_SLOTS + 31 {
            cache.insert(sparse(i), b"new", 7);
        }
        assert_eq!(cache.order, [1, 2, 3, 4]);
        assert_eq!(cache.stats.scan_bypasses, (MAX_MOUNT_SLOTS + 31) as u64);
        assert_eq!(cache.sample().residency.two_chance_bytes, 12);
        assert_eq!(governor.total_used(), charge);

        // A new sparse set shares none of its identities with the old
        // epoch. Its turn still reaches the anchor on the next epoch.
        let start = 2 * MAX_MOUNT_SLOTS;
        let mut admitted = false;
        for i in (start..start + 32).cycle().take(2 * MAX_MOUNT_SLOTS) {
            cache.insert(sparse(i), b"new", 7);
            if cache.stats.evictions != 0 {
                admitted = true;
                break;
            }
        }
        assert!(admitted);
        for i in start..start + 32 {
            cache.insert(sparse(i), b"new", 7);
        }
        assert!(cache.order.iter().copied().eq((start + 28..start + 32).map(sparse)));
        assert_eq!(governor.total_used(), charge);
    }

    #[test]
    fn exact_scan_history_keeps_neighbors_but_forgets_changed_inodes() {
        let (mut cache, _) = hot_mounted_set();
        cache.insert(63, b"new", 7);
        cache.insert(64, b"new", 7);
        cache.insert(65, b"new", 7);
        cache.invalidate(64);
        // Same bit in another group, and changed generation or length
        // in the same group, cannot inherit a prior observation.
        cache.insert(129, b"new", 7);
        cache.insert(64, b"new", 7);
        cache.insert(65, b"new", 8);
        cache.insert(65, b"size", 7);
        assert_eq!(cache.stats.scan_bypasses, 7);
        cache.insert(65, b"new", 7);
        assert_eq!(cache.order, [2, 3, 4, 65]);
        assert_eq!(cache.stats.scan_bypasses, 7);
    }

    #[test]
    fn scan_reuse_does_not_inherit_sibling_credit() {
        let (mut cache, governor) = hot_mounted_set();
        let home = governor.partition_limit([1; 16].into(), BudgetCategory::DataCache);
        let local = governor.total_used();
        governor.admit_for_partition([2; 16].into(), BudgetCategory::DataCache, home).unwrap();
        governor.admit_for_partition([3; 16].into(), BudgetCategory::DataCache, home - local).unwrap();

        cache.insert(5, b"larger", 7);
        assert_eq!(cache.stats.scan_bypasses, 1);
        assert!(cache.denied.find(5).is_none());
        cache.insert(5, b"larger", 7);
        assert_eq!(cache.stats.pressure_deferrals, 1);
        cache.insert(5, b"larger", 7);
        assert_eq!(cache.stats.pressure_retry_failures, 1);
        assert_eq!(cache.order, [1, 2, 3, 4]);
        assert_eq!(cache.sample().residency.two_chance_bytes, 12);
        assert_eq!(governor.total_used(), 2 * home);
    }

    #[test]
    fn scan_bypasses_count_only_skipped_fills_and_survive_retirement() {
        let (mut cache, _) = hot_mounted_set();
        cache.insert(6, b"wider", 7);
        cache.insert(5, b"new", 7);
        cache.insert(5, b"new", 7);
        assert_eq!((cache.stats.refused_fills, cache.stats.scan_bypasses), (2, 2));
        assert_eq!(cache.stats.scan_bypassed_fill_bytes, 8);
        cache.clear();
        let combined = cache.stats.plus(cache.stats);
        assert_eq!((combined.refused_fills, combined.scan_bypasses), (4, 4));
        assert_eq!(combined.scan_bypassed_fill_bytes, 16);
        assert!(combined.to_string().contains("scan_bypasses=4 scan_bypassed_fill_bytes=16"));
        let (mut full, _) = hot_mounted_set();
        full.stats.refused_fills = u64::MAX;
        full.stats.scan_bypasses = u64::MAX;
        full.stats.scan_bypassed_fill_bytes = u64::MAX - 2;
        assert_eq!(full.stats.plus(combined).scan_bypassed_fill_bytes, u64::MAX);
        full.insert(5, b"new", 7);
        assert_eq!(full.stats.scan_bypasses, u64::MAX);
        assert_eq!(full.stats.scan_bypassed_fill_bytes, u64::MAX);
        assert_eq!(full.stats.plus(combined).scan_bypasses, u64::MAX);
    }

    #[test]
    fn hot_scan_requires_exact_reuse_and_never_blocks_a_repeated_window() {
        let (mut cache, _) = hot_mounted_set();
        cache.insert(5, b"new", 7);
        cache.insert(5, b"new", 8);
        cache.insert(5, b"ab", 8);
        assert_eq!(cache.stats.refused_fills, 3);
        cache.insert(5, b"ab", 8);
        assert_eq!(cache.order, [2, 3, 4, 5]);
        assert_eq!(cache.hot_scan.mode, ScanMode::Idle);
        let (mut cache, _) = hot_mounted_set();
        cache.insert(5, b"new", 7);
        cache.invalidate(5);
        cache.insert(5, b"new", 7);
        assert_eq!(cache.stats.refused_fills, 2);
        cache.fill(5, Some(0), b"new", 7);
        assert_eq!(cache.order, [2, 3, 4, 5]);
        assert_eq!(cache.stats.window_fills, 1);
        let (mut cache, _) = hot_mounted_set();
        cache.insert(5, b"new", 7);
        cache.clear();
        assert_eq!(cache.hot_scan.mode, ScanMode::Idle);
        assert_eq!(cache.hot_scan.last, None);
    }

    #[test]
    fn repeated_payload_hits_outlast_a_pass_but_age_under_pressure() {
        let mut cache = ReadCache::new(2);
        cache.fill(1, Some(0), b"head", 3);
        cache.insert(2, b"second", 3);
        for _ in 0..8 {
            assert_eq!(cache.get_through_eof(1, 0, 4, 3), Some(b"head".to_vec()));
        }
        assert_eq!(cache.get_range(2, 0, 6, 3), Some(b"second".to_vec()));
        assert_eq!(cache.data[&1].chances, MAX_CHANCES);
        cache.insert(3, b"third", 3);
        assert_eq!(cache.order, [1, 3]);
        assert_eq!(cache.data[&1].chances, 0);
        cache.insert(4, b"fourth", 3);
        assert_eq!(cache.order, [3, 4]);
        assert_eq!(cache.stats.evicted_bytes, 10);
    }

    #[test]
    fn planned_victim_bytes_match_clock_with_mixed_weights_and_replacement() {
        // Distinct powers of two identify the exact set, not just its size.
        for pattern in 0..81 {
            for replace in 0..=4 {
                let mut cache = ReadCache::new(4);
                let mut code = pattern;
                for id in 0..4 {
                    cache.insert(id, vec![1; 1 << id], 1);
                    cache.data.get_mut(&id).unwrap().chances = code % 3;
                    code /= 3;
                }
                let planned: Vec<_> = (0..=15)
                    .map(|limit| cache.refill_victim_bytes(replace, limit))
                    .collect();
                let mut removed = cache.discard(replace).unwrap_or(0);
                cache.order.retain(|&id| id != replace);
                for limit in (0..=15).rev() {
                    while cache.data.len() >= cache.bound || cache.current_bytes > limit {
                        removed += cache.evict().0;
                    }
                    assert_eq!(planned[limit], removed, "{pattern} {replace} {limit}");
                }
            }
        }
    }

    #[test]
    fn all_referenced_entries_still_make_space() {
        let mut cache = ReadCache::new(2);
        cache.insert(1, b"first", 0);
        cache.insert(2, b"second", 0);
        assert!(cache.get_range(1, 0, 5, 0).is_some());
        assert!(cache.get_range(2, 0, 6, 0).is_some());
        cache.insert(3, b"third", 0);
        assert!(cache.get_range(1, 0, 5, 0).is_none());
        assert_eq!(cache.used_bytes(), 11);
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
    fn complete_current_file_answers_through_eof() {
        let mut cache = ReadCache::new(1);
        cache.insert(1, b"short", 4);
        assert_eq!(
            cache.get_through_eof(1, 0, 4096, 4),
            Some(b"short".to_vec())
        );
        assert_eq!(cache.get_through_eof(1, 3, 4096, 4), Some(b"rt".to_vec()));
        assert_eq!(cache.get_through_eof(1, 5, 4096, 4), Some(Vec::new()));
        assert_eq!(cache.get_through_eof(1, 6, 4096, 4), None);
        assert_eq!(cache.get_through_eof(1, 0, 4096, 5), None);
    }

    #[test]
    fn get_range_exact_length_hit() {
        let mut cache = ReadCache::new(4);
        cache.insert(1, b"exact".to_vec(), 0);
        assert_eq!(cache.get_range(1, 0, 5, 0), Some(b"exact".to_vec()));
    }

    #[test]
    fn get_range_miss_returns_none() {
        let mut cache = ReadCache::new(4);
        assert_eq!(cache.get_range(99, 0, 5, 0), None);
    }

    #[test]
    fn default_constructor_uses_default_byte_limit() {
        let cache = ReadCache::new(256);
        assert_eq!(cache.max_bytes, DEFAULT_READ_CACHE_MAX_BYTES);
        assert_eq!(cache.used_bytes(), 0);
    }
}
