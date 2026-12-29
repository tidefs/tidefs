// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One immutable file per admitted image, not per hit or handle. See
//! proofs/local-root/HostedReadProjection.v. Only the cache lock admits;
//! final completion can return its credits without acquiring that lock.
use super::*;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use tidefs_local_object_store::host_io::{HostIo, Image, MAX_IMAGE, ReadBacking, ReadWindow};
use tidefs_local_filesystem::{HostedReadData, ResidentInterval};

// A process may import many datasets. Leave at least seven eighths of the
// soft limit for members, service sockets, replies, and other foreground I/O.
static DESCRIPTORS: AtomicUsize = AtomicUsize::new(0);
const MAX_DESCRIPTORS: usize = 256;

struct Descriptor;

impl Descriptor {
    fn acquire() -> Option<Self> {
        use rustix::process::{getrlimit, Resource};
        let soft = getrlimit(Resource::Nofile).current.unwrap_or(u64::MAX);
        let cap = (soft / 8).min(MAX_DESCRIPTORS as u64) as usize;
        DESCRIPTORS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            (used < cap).then_some(used + 1)
        }).ok()?;
        Some(Self)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        DESCRIPTORS.fetch_sub(1, Ordering::Release);
    }
}

// The process page size need not be the logical read window size. The
// production rustix dependency has no param feature. Parse just the native
// AT_PAGESZ pair once; if the kernel does not expose it, refuse retention.
fn page_size() -> Option<usize> {
    use std::io::Read;
    static PAGE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *PAGE.get_or_init(|| {
        let mut auxv = std::fs::File::open("/proc/self/auxv").ok()?;
        let mut word = [0; size_of::<usize>()];
        for _ in 0..128 {
            auxv.read_exact(&mut word).ok()?;
            let key = usize::from_ne_bytes(word);
            if key == 0 { break; }
            auxv.read_exact(&mut word).ok()?;
            if key == libc::AT_PAGESZ as usize {
                let size = usize::from_ne_bytes(word);
                return (size.is_power_of_two() && size >= PAGE_BYTES).then_some(size);
            }
        }
        None
    })
}

struct Payment {
    outstanding: Arc<AtomicUsize>,
    budget: Option<ReadCacheBudget>,
    // A row covers one bounded image or one fixed-size index. The index
    // limit counts even the part already paid on the same governor.
    bytes: u32,
    new_bytes: u32,
}

impl Payment {
    fn reserve(ledger: &Arc<AtomicUsize>, budget: Option<&ReadCacheBudget>, bytes: usize,
               limit: usize, prepaid: usize) -> Option<Self> {
        // A single producer under the cache mutex. Drops can only decrease
        // outstanding. A detached generation cannot feed a new admission.
        if ledger.load(Ordering::Acquire).checked_add(bytes)? > limit { return None; }
        let new_bytes = u32::try_from(bytes.checked_sub(prepaid)?).ok()?;
        let total = u32::try_from(bytes).ok()?;
        let budget = if let Some(ReadCacheBudget(governor, dataset)) = budget {
            governor.admit_for_partition(*dataset, BudgetCategory::DataCache, u64::from(new_bytes)).ok()?;
            Some(ReadCacheBudget(governor.clone(), *dataset))
        } else {
            None
        };
        ledger.fetch_add(bytes, Ordering::AcqRel);
        Some(Self { outstanding: Arc::clone(ledger), budget, bytes: total, new_bytes })
    }
}

impl Drop for Payment {
    fn drop(&mut self) {
        if let Some(ReadCacheBudget(governor, dataset)) = &self.budget {
            governor.release_for_partition(*dataset, BudgetCategory::DataCache, u64::from(self.new_bytes));
        }
        self.outstanding.fetch_sub(self.bytes as usize, Ordering::Release);
    }
}

// Field order matters: close and unmap before returning either credit.
struct Storage {
    backing: Backing,
    _payment: Payment,
}

enum Backing {
    Owned(Image, Descriptor),
    Shared(ResidentInterval),
}

impl Storage {
    fn bytes(&self) -> &[u8] {
        match &self.backing {
            Backing::Owned(image, _) => image,
            Backing::Shared(interval) => interval.bytes(),
        }
    }
}

impl ReadBacking for Storage {
    fn window(&self) -> std::io::Result<ReadWindow<'_>> {
        match &self.backing {
            Backing::Owned(image, _) => Ok(ReadWindow::entire(image)),
            Backing::Shared(interval) => interval.window(),
        }
    }
}

/// The adapter must keep this loan through the last submitted host use.
/// Invalidation removes lookup authority, not the pre-existing reply's pin.
#[derive(Clone)]
pub(crate) struct HostedRead {
    backing: Arc<Storage>,
    range: Range<usize>,
    window: bool,
}

impl HostedRead {
    pub(crate) fn start(self, host: &HostIo, binding: (u64, u64))
        -> Result<tidefs_local_filesystem::HostedRead, tidefs_types_vfs_core::Errno>
    {
        tidefs_local_filesystem::HostedRead::from_cache(host, binding, self.backing, self.range)
    }
    pub(crate) fn range(&self) -> Range<usize> { self.range.clone() }
    pub(super) fn is_window(&self) -> bool { self.window }
    pub(crate) fn bytes(&self) -> &[u8] { &self.backing.bytes()[self.range()] }
}

impl AsRef<[u8]> for HostedRead {
    fn as_ref(&self) -> &[u8] { self.bytes() }
}

struct Row {
    generation: u64,
    page: Option<u32>,
    backing: Arc<Storage>,
    recent: bool,
}

impl Row {
    fn range(&self, offset: u64, size: u32, minimum: u64, through_eof: bool) -> Option<Range<usize>> {
        if self.generation < minimum || (self.page.is_some() && !through_eof) { return None; }
        let base = u64::from(self.page.unwrap_or(0)) * WINDOW_UNIT;
        let start = usize::try_from(offset.checked_sub(base)?).ok()?;
        let mut end = start.checked_add(size as usize)?;
        let len = self.backing.bytes().len();
        if self.page.is_none() && through_eof { end = end.min(len); }
        (start < end && end <= len && end - start <= MAX_IMAGE).then_some(start..end)
    }
}

type Index = HashMap<u64, Row, RandomState>;

// A separate index keeps the heap entry's size, clock and charge unchanged.
// This fixed-size index never grows on a hit, and clear drops the tables.
pub(super) struct Hosted {
    rows: Index,
    order: VecDeque<u64>,
    tables: Option<Payment>,
    live: Arc<AtomicUsize>,
}

impl std::fmt::Debug for Hosted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hosted").field("resident", &self.rows.len())
            .field("charged", &self.charged()).finish()
    }
}

impl Hosted {
    pub(super) fn new() -> Self {
        Self { rows: Index::default(), order: VecDeque::new(), tables: None,
               live: Arc::new(AtomicUsize::new(0)) }
    }

    pub(super) fn charged(&self) -> usize { self.live.load(Ordering::Acquire) }

    pub(super) fn table_bytes(&self) -> usize {
        self.tables.as_ref().map_or(0, |p| p.bytes as usize)
    }

    fn fund_index(&mut self, bound: usize, limit: usize, budget: Option<&ReadCacheBudget>) -> Option<()> {
        if self.tables.is_some() { return Some(()); }
        let mut rows = Index::default();
        let mut order = VecDeque::new();
        rows.try_reserve(bound).ok()?;
        order.try_reserve_exact(bound).ok()?;
        let bytes = rows.allocation_size().checked_add(order.capacity() * size_of::<u64>())?
            .checked_add(size_of::<Self>() + size_of::<AtomicUsize>() + 2 * size_of::<usize>())?;
        let payment = Payment::reserve(&self.live, budget, bytes, limit, 0)?;
        self.rows = rows;
        self.order = order;
        self.tables = Some(payment);
        Some(())
    }

    pub(super) fn remove(&mut self, ino: u64) -> Option<usize> {
        let row = self.rows.remove(&ino)?;
        self.order.retain(|&id| id != ino);
        Some(row.backing.bytes().len())
    }

    pub(super) fn clear(&mut self) -> (u64, u64) {
        let count = self.rows.len() as u64;
        let bytes = self.rows.values().map(|row| row.backing.bytes().len() as u64).sum();
        self.rows = Index::default();
        self.order = VecDeque::new();
        self.tables = None;
        (count, bytes)
    }

    pub(super) fn inode_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.rows.keys().copied()
    }

    pub(super) fn residency(&self, out: &mut ReadCacheResidency) {
        out.table_bytes += self.table_bytes() as u64;
        for row in self.rows.values() {
            let len = row.backing.bytes().len() as u64;
            if row.page.is_none() {
                out.whole_files += 1;
                out.whole_file_bytes += len;
            } else {
                out.one_window_entries += 1;
                out.windows += 1;
                out.window_bytes += len;
                if len > WINDOW_UNIT {
                    out.large_windows += 1;
                    out.large_window_bytes += len;
                }
            }
            if row.recent { out.one_chance_bytes += len; } else { out.zero_chance_bytes += len; }
        }
    }

    fn retire(&mut self) -> Option<usize> {
        // A hit buys a second chance. One bounded sweep suffices even if
        // every directory row is pinned; never wait for the service here.
        for _ in 0..self.order.len() * 2 {
            let ino = self.order.pop_front()?;
            let row = self.rows.get_mut(&ino)?;
            if std::mem::take(&mut row.recent) || Arc::strong_count(&row.backing) > 1 {
                self.order.push_back(ino);
            } else {
                return self.rows.remove(&ino).map(|row| row.backing.bytes().len());
            }
        }
        None
    }

    pub(super) fn retain(&mut self, ino: u64, page: Option<u32>, data: &[u8], result: Option<&HostedReadData>, generation: u64,
              bound: usize, limit: usize, budget: Option<&ReadCacheBudget>) -> Option<()> {
        let bound = bound.min(MAX_DESCRIPTORS);
        if bound == 0 || data.is_empty() || data.len() > MAX_IMAGE { return None; }
        let align = page_size()?;
        let shared = result.and_then(|result| {
            let ReadCacheBudget(ledger, dataset) = budget?;
            if !std::ptr::eq(result.bytes(), data) { return None; }
            result.resident_for(ledger, *dataset)
        });
        let prepaid = shared.as_ref().map_or(0, ResidentInterval::backing_bytes);
        let cost = prepaid.max(data.len()).checked_next_multiple_of(align)?
            .checked_add(size_of::<Storage>() + 2 * size_of::<usize>())?;
        if cost > limit { return None; }
        self.fund_index(bound, limit, budget)?;
        if cost > limit.saturating_sub(self.table_bytes()) { return None; }
        if let Some(old) = self.rows.get(&ino) {
            if old.generation > generation { return None; }
            if old.generation == generation && old.page.is_none() && page.is_some() { return None; }
        }
        self.remove(ino);
        while self.rows.len() >= bound || self.charged() > limit - cost {
            self.retire()?;
        }
        let (backing, payment) = if let Some(view) = shared {
            // Retain the original charge. Pay just the index, rounding
            // and loan overhead here, not a second resident payload.
            let payment = Payment::reserve(&self.live, budget, cost, limit, prepaid)?;
            (Backing::Shared(view), payment)
        } else {
            // Assembly, guarded reads and returning-only records cannot
            // donate their transient credits to a cache.
            let descriptor = match Descriptor::acquire() {
                Some(descriptor) => descriptor,
                None => { self.retire()?; Descriptor::acquire()? }
            };
            let payment = Payment::reserve(&self.live, budget, cost, limit, 0)?;
            (Backing::Owned(Image::copy_from(data).ok()?, descriptor), payment)
        };
        let backing = Arc::new(Storage { backing, _payment: payment });
        self.rows.insert(ino, Row { generation, page, backing, recent: false });
        self.order.push_back(ino);
        Some(())
    }

    pub(super) fn lookup(&mut self, ino: u64, offset: u64, size: u32, minimum: u64,
              through_eof: bool) -> Option<HostedRead> {
        let row = self.rows.get_mut(&ino)?;
        let range = row.range(offset, size, minimum, through_eof)?;
        row.recent = true;
        Some(HostedRead { backing: Arc::clone(&row.backing), range, window: row.page.is_some() })
    }
}
