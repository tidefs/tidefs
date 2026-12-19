# Cache Page Authority Model

This document is the narrow repo-tracked authority table for TideFS cache
classification vocabulary and cache-layer ownership. It names which cache
layers are authoritative, derived, optional, or experimental so source comments
can share one boundary for FUSE read cache, page cache, ARC, L2ARC, dirty
tracking, writeback, inode metadata cache, path-lookup cache, and future
kernel page-cache roles.

This is not an end-to-end page-cache/writeback/mmap durability proof, a kernel
page-cache completion claim, production readiness evidence, or
OpenZFS/Ceph-class successor evidence. Those broader claims remain governed by
`docs/DOCUMENTATION_AUTHORITY_REGISTER.md`, `docs/REVIEW_TODO_REGISTER.md`,
and `validation/claims.toml`.

`tidefs-local-filesystem` has no local whole-file content cache. Dirty overlay
reads use the write buffer, while committed full and range reads return through
current Pool placement authority. The FUSE daemon's `ReadCache` and
`tidefs-cache-core::PageCache` remain separate dispatch paths. Issue #2538
removed an unused worker-owned `ReadCache` trait and the reverse dependency
that implemented it in cache-core; that contraction does not claim that the
live daemon cache has been consolidated onto cache-core.

## Authority Classes

| Class | Meaning |
|---|---|
| **Authoritative** | This layer decides the named in-flight ownership, placement, dirty-state, or metadata-cache fact for its declared scope. It does not imply durability or publication authority outside that scope. |
| **Derived** | This layer is a mirror or acceleration structure backed by an authoritative source.  It never decides publication success, recovery root selection, or durability.  Losing every entry cannot change visible committed truth. |
| **Optional** | This layer is available for performance but not required for correctness.  The system must function correctly with the layer disabled or absent. |
| **Experimental** | This layer is a target or transitional integration surface whose behavior must stay claim-gated until runtime validation covers the exact declared mode. |

## Authority Table

| Cache Layer | Location | Data Scope | Dirty Ownership | Classification | Kernel Role |
|---|---|---|---|---|---|
| **PageCache** | `tidefs-cache-core` | Page-granularity read cache (4 KiB pages) with LRU eviction, dirty tracking, and writeback coordination | Authoritative for dirty pages in flight; writeback lifecycle gates this cache layer's dirty-page ownership handoff | **Authoritative** | Mirrors kernel page cache in FUSE mode |
| **WeightedArc** | `tidefs-cache-core` | Generic ARC eviction policy (T1/T2/B1/B2) with byte-weight tracking for metadata entries | None (metadata-only, no dirty data) | **Authoritative** (for metadata placement) | ARC policy may inform kernel LRU |
| **L2ARC** | `tidefs-cache-core` | RAM-backed model of a second-level read cache; not a device-backed runtime | None -- modeled entries have an authoritative backing copy | **Experimental** | No installed NVMe/SSD path |
| **InodeCache** | `tidefs-local-filesystem` | ARC of derived inode and directory records; ordinary mounts share an 8 MiB resident weight limit per Pool owner and 4 MiB per dataset | None (metadata-only) | **Derived** | Future kernel inode cache |
| **local-fs PageCache** | `tidefs-local-filesystem/src/page_cache/` | Page cache mirroring object-store content with its own DirtyPageTracker and reclaim | Derived from object store; never authoritative for durability | **Derived** (delegates to cache-core PageCache for page-level authority) | Merged into kernel page cache in kernel mode |
| **DirtyPageTracker (range)** | `tidefs-local-filesystem/src/dirty_page_tracker.rs` | Per-inode dirty range tracking with coalescing for writeback flush path | Authoritative for dirty byte ranges awaiting flush | **Authoritative** | Replaced by kernel dirty-folio tracking in kernel mode |
| **DirtySet** | `tidefs-local-filesystem/src/writeback.rs` | Writeback dirty accounting: data bytes, metadata ops, dirty inodes, catalog dirty flag | Authoritative for dirty-state classification and commit-group triggers | **Authoritative** | Replaced by kernel writeback in kernel mode |
| **FUSE ReadCache** | `tidefs-posix-filesystem-adapter-daemon` | Whole files or repeated read windows keyed by inode within each mount. Ordinary mounts share a 32 MiB retained-payload limit per live Pool owner, with 16 MiB per dataset. | None (non-authoritative by design) | **Derived** (not dispatched through cache-core PageCache) | Not applicable in kernel mode |
| **FUSE WritebackInodeCache** | `tidefs-posix-filesystem-adapter-daemon` | Buffered-write inode cache for FUSE writeback-cache path | Delegated to local-filesystem writeback path | **Derived** | Not applicable in kernel mode |
| **FUSE writeback cache** | `tidefs-posix-filesystem-adapter-daemon` | Optional buffered-write cache in the FUSE daemon hot path | Delegated to local-filesystem writeback path; gated behind `--writeback-cache` flag | **Optional** (off by default per A11/A16 red gate) | Not applicable in kernel mode |
| **Kernel page cache** | Linux 7.0 VFS | Native kernel folio/page cache for FUSE and kmod mounts | Authoritative in kernel mode; mirrors userspace authorities in FUSE mode | **Authoritative** (kernel mode) / **Experimental** (FUSE mode: kernel decides eviction) | Definitive |

## Invariants

1. No two cache layers may hold overlapping dirty-data authority for the same
   byte range.  The authoritative dirty owner for in-flight page data is
   `tidefs-cache-core::PageCache`.  The authoritative dirty owner for
   writeback accounting is `tidefs-local-filesystem::DirtySet`.

2. The local filesystem has no whole-file content mirror. Dirty bytes come
   from the write buffer; committed content reads must retain current Pool
   placement authority.

3. The FUSE daemon `ReadCache` in `read_cache.rs` is **Derived**, but its live
   adapter dispatch remains separate from `tidefs-cache-core::PageCache`.
   Consolidation must change that carrier path explicitly; deleting the local
   filesystem cache alone does not establish it. Adapter code may consume
   cache-core APIs, but cache-core must not depend upward on adapter-owned
   traits or worker packages.

   A whole-file fill checks the generation and pays for the retained copy
   before installing it. A first refusal leaves the resident set intact.
   On a repeat for the same inode and generation, a managed mount can
   replace one unreferenced payload in a larger sibling of the same Pool.
   The victim must fund all growth and leave the donor at least as large
   as the recipient. Busy mounts can decline. The reader receives the
   authoritative bytes whether or not the cache retains a copy.

   `tidefsctl pool status` reports activity and charges per Pool, plus
   charges per dataset. The 40 MiB Pool governor separates the 32 MiB
   payload and 8 MiB inode reservations. An inode lookup or directory
   reply does not require retention. The inode budget charges ARC records,
   tables, history buffers, and detached open-file read views. A detached
   view retains the file identity and member source, not a second inode
   record. The charge stays with the view until its final reference drops.
   These charges exclude the live namespace, transient replies, kernel
   pages and dirty bytes. They do not measure process RSS.

   Ordinary Linux FUSE owners can share a host reservation policy. Each
   admitted Pool reserves its full 40 MiB envelope for the lifetime of the
   governor. A Pool that did not reserve a slot serves reads normally but
   retains neither class; it can retry admission on the next mount. The
   [host setup and two-owner check](../validation/mounted-ram-admission/README.md)
   explain the policy scope and crash behavior.

4. The local-filesystem `page_cache/` module is classified as **Derived**. It
   mirrors object-store content for read acceleration and must never be cited
   as the authoritative source for durability or recovery. Authority lives in
   the object store and the committed root-slot chain. Its `DirtyPageTracker`
   (BTreeSet-based) is a shadow of the authoritative `DirtyPageTracker` (range
   coalescing) in `dirty_page_tracker.rs`.

5. `L2ARC` is explicitly **non-authoritative**: device failure is survivable.
   Every L2ARC entry has an authoritative copy on main pool devices.  BLAKE3
   checksums are used for on-device integrity verification only, not as a
   generic proof marker.

6. In FUSE userspace mode, the Linux kernel page cache is the primary
   byte-residency plane.  Userspace keeps mirrors, dirty-epoch state, and
   staging buffers only.  The `tidefs-cache-core::PageCache` mirrors the
   kernel page cache for read acceleration.

7. In full-kernel mode (kmod-posix-vfs), the kernel page cache is the single
   authoritative byte-residency plane.  All userspace cache layers are absent
   or disabled.  Dirty tracking and writeback are kernel-native.

## Eviction And Flush Boundaries

| Layer | Trigger | Authority update |
|---|---|---|
| L2ARC | Ghost-hit filter eviction, index capacity pressure, device trim | L2ArcIndex entry removal, circular-log overwrite |
| local-fs PageCache | Dirty page flush completion, memory pressure reclaim | `DirtyPageTracker::mark_clean`, `reclaim::evict_clean_pages` |
| DirtyPageTracker (range) | Writeback flush completion | `flush_inode` removal |
| FUSE writeback cache | `fsync`/`fdatasync`/`O_SYNC`/commit barrier | Writeback daemon flush + commit-group sync |

## Reclaim and Memory Pressure

- **cache-core PageCache**: LRU eviction of clean, unpinned pages.  Dirty
  pages are skipped during automatic eviction and must be written back first.
- **local-fs PageCache**: High/low watermark reclaim
  (`DEFAULT_PAGE_CACHE_HIGH_WATERMARK_BYTES` /
  `DEFAULT_PAGE_CACHE_LOW_WATERMARK_BYTES`).  Clean pages may be evicted under
  memory pressure after dirty ownership has been cleared.
- **WeightedArc**: Byte-weight capacity enforcement with ghost-list adaptive
  sizing.  Eviction from T1/T2 into B1/B2 ghost lists, with ghost cap
  enforcement (`2 * max_bytes`, `2 * max_entries`).
- **L2ARC**: Circular log-structured device with implicit overwrite eviction.
  Index capacity enforcement via random entry removal.
- **InodeCache**: LRU eviction with byte-weight caps via ARC p-adaptation.

### Read file-open permission metadata from one inode

At `tidefs/tidefs@fe18892d0`, the adapter asked the engine for the access
ACL and then for attributes before checking permission on each file open.
The local owner probed the inode ARC twice for the same record while
holding the engine lock. Project both from the same selected inode. Keep
the canonical xattr encoding, visible size and allocated block count.
Use the original pair of calls for a redirected dataset root and as the
VFS default. Propagate attribute errors as before.

Only metadata comes from the cache. Check the current caller and flags
on each open, before handle allocation or truncation. Keep the engine's
own target check. Verify denial, a named-user grant, revocation, sparse
metadata and missing inodes. Count ARC probes across mounted warm reopens
and compare elapsed time, including warmup, with the original build.

### Repeated inode lookups at the dataset byte limit

At `tidefs/tidefs@4cd68b809`, a mounted extended-attribute read calls
`get_xattr_by_inode`, then `inode`. On a miss, `InodeCache::insert`
plans victims by resident weight and entry count. The governor also
charges tables, eviction history and other users of the same partition.
The 93-attribute mounted test saw 50 budget refusals without an eviction.
A hot record can keep missing before the ARC reaches its own target.

Keep the governor as the only admission authority. Rather than raising
the allowance or reclaiming a sibling's metadata, try one local exchange
on repeat demand (a second refused fill or eviction history for that
inode) when the original plan had no victim. Inspect at most four old
records in each lane. One clean, unpinned record must pay for the
incoming record and its table capacity. Limit the
victim to twice the incoming weight so a small miss cannot drop a large
record. No suitable victim means no change. Eviction history still needs
its own admission. Keep at most four inode numbers per engine, newest first. A refusal
or consumed ghost supplies evidence for that inode alone. Removal or
invalidation forgets it. A new admission or cache clear forgets all
four. The hints hold no data or credit, need no heap space and do not
survive export.

On `tidefs/tidefs@06a8818cd`, the single hint lost all evidence across
four alternating strict `fstat` calls. Each opened path had one refused
record, and the next seven rounds still missed all 28 probes. Compare
this trace with four hints, checking exact inode identities, reimported
attributes and the quiet sibling's charge. An extra hint can trigger an
earlier local eviction, but only a repeated probe can spend it.

The risk is churn: a single syscall can issue several internal probes.
Compare the same mounted attribute scan and repeated descriptor reads
against unchanged TideFS. Check exact bytes, quiet sibling charges,
protected refill refusal and read-only reopen. Reject the design if the
repeat still misses, memory grows beyond either limit, or the cost of
replacement outweighs the saved work. Report syscall throughput and p95
separately from hit counts. An OpenZFS comparison requires the same
attribute sizes, persistence and cache pressure; this local control does
not establish that comparison or a clustered result.

### Project inode attributes on a cache hit

At `tidefs/tidefs@45278461b`, the local VFS clones a full inode for a
`getattr` or a successful child `lookup`. A stat of a file with eight
48 KiB extended attributes copies 384 KiB of values it cannot return.
Borrow the selected ARC record to produce only the fixed-size reply.
Keep the current metadata-only parent check and the directory lookup.
A cached path still cannot establish that the name exists.

Use the same write-buffer high-water mark as the owned inode path. The
low-level getter derives logical blocks from that visible size. Mounted
stat still takes allocated blocks from the extent allocator, including
reservations beyond EOF. Neither path retains the projected reply here.
Check the two block rules separately and compare live ARC hits on sparse
files with and without large attributes. A kernel or adapter reply hit
that skips the inode cache does not measure this change.

### Distinguish repeated hits from a single pass

At `tidefs/tidefs@d808772d6`, reading every resident entry once makes
all the reference bits equal. Inserting a file then evicts the oldest
entry even if that file just served a hundred extra reads. Keep two
chances in the byte that held the reference bit. Each nonempty hit adds
one up to two. On replacement the queue spends one chance each time it
passes the entry. At most two full turns precede a victim. The sibling
walk can take only entries with no chances left.

Price the refill before changing the queue. With no intervening hits,
entries leave in their initial chance order, oldest first among ties.
Use that order to sum victim bytes without moving the queue. A denied
refill must spend no chances. The extra pass can increase work when all
entries are hot. Compare the plan and the queue for mixed sizes, verify
that old protection expires under continued pressure, and test a mounted
scan of the full queue with one frequently reused file.

### Keep the header beside several larger ranges

At `tidefs/tidefs@209482eac`, a 4 KiB header can share an entry with
one larger range, but a second body replaces the first. A group of
larger reads that arrives first can't take the header at all.

Use the existing paid bitmap for naturally aligned body windows and
store the header before the packed bytes. The header occupies no bit.
A body starts at a positive multiple of its width, so even the first
possible body leaves a gap after the header. Check coverage and promote
body positions independently of header hits. Keep the 1 MiB payload cap,
including the header. Grow only with fresh credit for the added bytes
and any bitmap growth. If a header doesn't fit, keep the body group.

On pressure trim the entry to the header and the preferred body. Return
the bitmap charge with the dropped bytes. Pool status counts the header
in the total but excludes it from larger windows. Verify both fill orders,
gaps, replacement, trim, refusal, overwrite and reimport. Compare both
builds with OpenZFS across writable opens, including the first two passes.

### Reuse a 4 KiB header with a larger body read

At `tidefs/tidefs@5cbc3b46a`, switching read sizes clears the miss
hint. Alternating a 4 KiB header with one 64 KiB range on writable
reopens can't build evidence for either window.

Keep one header observation independent of a larger body size. Limit
this exception to a full first page and a disjoint power-of-two body
from 8 through 128 KiB. Keep evidence within one inode and generation.
A different length at offset zero must still miss on first observation.
Keep the rule that a single scan admits no data.

Store the two windows in file order in one entry. Use a distinct layout
with the known 4 KiB split and the body's file page. The second fill
needs fresh credit and can't evict the first on refusal. Only join bytes
when the file offsets meet. Neither range proves EOF. Count both windows
in Pool status, but only the body in the large-window gauges. Keep the
current layout if a 4 KiB header would displace multiple large windows.

Check both fill orders, gaps, exact credit, generation changes and a
write to the body. Compare open, header read, body read and close on
both builds and OpenZFS. Include warmup. Reject a slower total, stale
hits or a new allocation in resident or miss metadata.

### Show current read cache contents by dataset

At `tidefs/tidefs@d3c72a7ae`, the owner groups mount activity by dataset
but reports payloads and remaining eviction chances only for the Pool.
Use each mount's existing sample for both totals after releasing the
adapter lock. Add all residency fields for the same dataset key. Do no
extra work on hits, fills or evictions.

Only activity survives detach. A missing or incomplete sample gives an
unavailable value for the matching charge, never a zero or another
mount's bytes. The governor samples charges separately. On a quiet Pool,
check that the rows partition each residency gauge, the three chance
counts partition payload bytes and each row accounts for its own charge.
Check that the child starts cold on remount and leaves the parent intact.

### Identify larger resident windows in Pool status

At `tidefs/tidefs@0d3e32a1e`, `window_bytes` and `windows` showed only
the average size across the Pool. Report the subset larger than 4 KiB.
Each entry holds equal-length windows, so compare its payload bytes
with 4 KiB times its window count. Exclude the bitmap, whole files and
unused positions. Add the two gauges to the existing status sample.
Like the other residency fields, they exclude detached mounts. Check
text and JSON on two live Pools, at the 4 KiB boundary and after a write.
No extra work belongs on the read path.

### Reuse larger reads across opens on a writable import

At `tidefs/tidefs@56962a0a8`, reading eight aligned ranges on each of
four opens missed on all 32 reads at each of 32, 64 and 128 KiB. Linux
sent one FUSE read per request. The adapter retained neither a whole file
nor any windows. The miss bitmap only tracked 4 KiB requests. Reopening
on a writable import must still let Linux discard old data.

Count slots in units of one aligned power-of-two request, from 4 KiB
through 128 KiB. Keep absolute file pages in the hint history and the
entry base. Convert them to slots only after checking alignment and a
common length. A slot represents a complete verified response, not an
estimate of which pages a reader might need next. Recover its width
from the payload length and bitmap population. Match only contiguous
covered bytes. Keep the existing whole-inode generation check and the
separate whole-file tag for EOF.

Bound one packed payload to 1 MiB even if the mask could represent more.
Keep both budget checks and the same trim and replacement policy. The
owner can drop clean data without a flush. No new kernel lifetime, dirty
state or recovery work follows from a hit.

Time open, eight buffered reads and close on a writable import and
OpenZFS with no page drops. Include both warmup passes. Reject a first
pass fill, a miss on a warm range that fits, a slower total, a hit
across a gap or stale bytes after an overwrite, truncate or reimport.
Test exact credit, a refusal, a change of width and a trim to a pair.

### Grow a packed span without rebuilding it on every append

At `tidefs/tidefs@78ba7d025`, reading 65 consecutive interior pages in
order could defeat both demand detection and retention. In a 64-bit
sliding mask the next lap drops the last page to record the first.
The last miss then drops the first again. The owner also rebuilt the
entire packed buffer on each admitted page, even on a sorted append.

Keep one paid entry per inode and one generation check per hit. Widen
the miss hints to 128 positions. This adds 32 bytes across four hints
on x86-64. Keep the eight-byte bitmap until the resident pages span
more than 64 positions. Then charge 16 bytes until trim or eviction. Put the bitmap
at the end so appends can reuse the allocation without moving the
prefix. A middle insertion moves the suffix. An allocator can still
move the buffer. A separate allocation per page would make a read
across pages gather multiple slices instead of using one checked slice.

Charge each added page and any bitmap growth before resizing. Preserve
the original bytes on failure and release any unused credit. Never
widen a bitmap during an unfunded replacement. Keep the existing trim
to the two preferred pages and the same invalidation and recovery rules.

Compare two passes and timed laps over 65 consecutive pages on the
mounted owner and OpenZFS. Reject if a scan admits pages, warm reads
still thrash, total read time regresses, a byte beyond coverage hits,
or an overwrite or reopen returns stale data. Exercise both bitmap
sizes under exact and one-byte-short limits, including a 128-page span.

### Include the file header in a packed span

At `tidefs/tidefs@64a8dbf24`, a repeated header could pair with one
other page but could not share a triple or bitmap. A file reader that
returned to byte zero could lose a much larger set of verified pages.
Use the same packed offsets for all 4 KiB pages, including the header.
Keep the independent header demand bit. A repeated page can complete a
triple containing page zero without an interior three-page cycle. The
layout tag, not the lowest page, distinguishes a whole file. A partial
copy must cover the entire request, including reads starting at zero.

Track the length of the displacement list in the hint's padding. Page
zero is valid in that list, but unused slots must not imply demand.
Preserve the eight-page bound, the existing charge and the hit path.
Check a 64-page loop starting at byte zero on both builds and OpenZFS.
Reject if a first pass fills the cache, an uncovered byte looks like EOF,
a scan replaces the new span or a write exposes stale bytes. Compare
warm hits and total read time including both warmup passes.

### Count attribute reply probes separately from the inode ARC

At `tidefs/tidefs@0eb3977d5`, a hit in the GETATTR reply table avoided
an engine probe but left no trace in Pool status. Count hits, misses and
expired misses under the existing table lock. A lookup or open can also
fill or refresh this table. Count stores and refused fills separately.
A zero lifetime or disabled table bypasses the counters. Neither a sweep
nor a status request counts as a probe.

Use the same mount inventory as the payload report. Under its lock, fold
each departing mount's final activity once after join. Retain neither
its entry count nor its table bytes. A busy table makes its Pool sample
unavailable, not zero. Sample payloads and attributes independently so
one busy lock doesn't hide the other report. An entry can expire before
a probe or sweep removes it. Report occupied slots without scanning for
expiry, along with table bytes already charged to the inode budget.

### Copy final activity after a carrier joins

A retiring carrier contributes only its activity since mount. Copy the
counters under each existing cache lock without inspecting resident
entries or admission history. Keep lock attempts independent. A failed
sample leaves that Pool's retired activity incomplete, not zero. Fold
once after join and before clearing caches or returning storage custody.
Live status still samples residency and history; the retirement path
adds no work to cache hits. `MountedReadResidency.v` checks that folding
retired activity does not depend on residency.

### Reuse a fixed GETATTR reply in Linux

At `tidefs/tidefs@5964a9558` a buffered open, random 4 KiB read and
close can hit in Linux yet still take three `GETATTR` round trips in
addition to `OPEN` and `RELEASE`. A trace of the preceding close change
counted 6,178 attribute requests for 2,056 opens including setup. Making
the owner's reply table faster still sends those requests. Omitting
`OPEN` would lose the owner's permission check and per-open I/O policy.

Let Linux keep a successful `GETATTR` result for the existing profile
lifetime on a fixed local read-only import. Require both the owner's
`NoAtime` policy and the Linux mount's `ro,noatime` flags. The mount
builder forces those flags on this path. A read through this mount
cannot advance either copy of the access time. A read-only adapter
alone gives no such guarantee. Exclude guest transport, child mounts,
writeback and strict mode. Keep the zero attribute lifetime in `LOOKUP`:
the first attribute refresh still uses the owner's `GETATTR` projection.
Do not change writable policies, owner error replies or the `OPEN` checks.

Use the kernel's existing inode cache. Allocate no new table, track no
new handles and count only requests that reach the owner in Pool status.
Kernel eviction and expiry can bring requests back sooner than expected.
The owner table remains subject to its own charge and expiry. Export
retires the mount. A new import gets its own view. This assumes no
external remount or change to the backing media under the owner.

Compare the whole reopen against the prior build and OpenZFS. Trace
callbacks outside the timer. Reject if a read moves atime, a later caller
can reuse the opener's privileges, a writable reimport sees stale bytes
or a repeated warm stat still needs the owner. Check explicit refresh,
expiry and mount replacement. Once attributes are warm, the remaining
per-open work still crosses the owner and can limit concurrent readers.

### Reuse fixed attributes inside the owner

At `tidefs/tidefs@510fdff27`, the read-only local owner repeated engine
work on every GETATTR because it also used the kernel's zero attribute
lifetime inside the daemon. Separate the two lifetimes. On a fixed
read-only local import with no atime updates, retain an attribute reply
in the existing per-mount table for the profile's attribute lifetime.
Charge the table to the existing Pool and dataset inode budgets. This
change kept the wire lifetime at zero. Fixed Linux host mounts can now
reuse the wire reply under the rule above. Strict mode keeps both
lifetimes at zero.

Check request admission before the probe. Resolve the caller only for
an engine miss. Keep stale inode errors, write-side fences and the
other mount policies unchanged. Verify with a retained descriptor,
read-only reopens and a writable reimport. Reject if a warm GETATTR
needs the engine, a bypassed mount retains the reply, or stat sees a
different access time after a read. This saves owner work, not requests.

### Separate inode refill evidence from victim choice

The four-key refill trial lost refusal evidence across a working-set
pass. The follow-up retained stat and xattr refusals in 64 buckets of
four exact inode keys under the same per-dataset budget. This avoided a
longer search or shared cross-dataset state. A successful insert forgot
only its own key. The 4 KiB table held no metadata, paid for no resident,
and vanished with the cache.

The [mounted trial](../validation/local-read-progress/README.md#check-inode-cache-adaptation-after-a-scan)
showed that remembering the demands was not enough. All 32 shifted
records entered on their first return, but some entered by replacing
earlier admissions. The trial retained 10 of that set on its fourth
pass. The existing policy stays in place. A replacement design needs a
separate reason to keep admitted repeat demand from paying for the next
peer. Test that decision under both a one-pass scan and sustained reuse,
without raising the existing budget or relying on cache state after
reimport.

### Place confirmed inode refills with frequent records

Keep the previous refusal-table size and bounded victim search. A
fixed-root stat or xattr that commits a paid pressure exchange has
already shown reuse through a same-operation refusal or an evicted
record. Insert it at the frequent lane's newest end. Other fills keep
the recent lane. The next exchange can still spend a suitable old
entry; recent admissions no longer displace each other just because
they start in the recent lane. Dirty and pinned records keep their
existing protection. This changes neither record data nor admission
credit.

The managed read-only Linux Pool root uses a table of 64 four-key
buckets to remember stat and getxattr refusals separately. The table
spends 4 KiB from the existing inode allowance; it cannot buy a
replacement. If the allocation fails or credit is unavailable, the
owner can use its four inline hints. The live Pool inode residency
reports `refusal_history_bytes` alongside the eviction `history_bytes`.
Clear and export discard the table; a root lookup during import can
allocate the empty table before the first application read.

The rule leaves writable mounts, attached child filesystems, and
clustered mounts on their existing policy. The mounted check keeps
the old 32-file set through a cold scan, admits a new 32-file set with
repeat evidence, and can still read the old set from the cache. This
workload fits both hot sets; it does not promise to retain both when
their combined weight exceeds the cap.

### Reuse a name without caching its attributes

At `tidefs/tidefs@10a2bd216`, a read-only local reopen could reuse the
file data but still had to resolve the name through FUSE. The explicit
read-only import fixes that name binding for the mount. On a successful
lookup, let Linux keep the binding for the profile's existing entry
lifetime. Strict mode keeps its zero lifetime.

Keep the `LOOKUP` attribute lifetime at zero. The first attribute
refresh still uses the `GETATTR` projection. This change left the
daemon's caches, negative replies and per-close lock release alone.

### Serve the last partial page on an attached filesystem

At `tidefs/tidefs@3da10a08f` a child mount admitted eight whole files,
but only the one ending on a page boundary hit on the next pass. Linux
can request a full final page. The child already uses `noatime` without
writeback caching, but its adapter checked coverage only up to the
requested byte count. It could not use a verified shorter EOF.

Select the local daemon policy when attaching the child. Keep its own
adapter and dataset charge under the same Pool governor. A buffered
read-only handle can use a complete copy through EOF only after checking
the entire inode generation, including writes beyond the read. A window
still needs full coverage. Keep daemon copies on a clean reader close,
not on a last unlinked close. Do not select fixed-import kernel page
retention, even for a child attached read-only. Leave root selection,
direct I/O and timestamp policy alone.

Compare the same eight mixed lengths on the child. Check delivered bytes,
actual hits, the same credit transfers and a reopen. Extend a warmed file
past a hole and check that the old EOF does not hide new data or zeros.

### Reopen on a read-only local import

At `tidefs/tidefs@58d6966bc`, Linux discarded clean pages on a buffered
reopen even when the local owner had imported the Pool read-only. In
that mode the regular file cannot change during the mount. Ask Linux to
keep the pages for a buffered read-only open with atime disabled. Linux
can still reclaim them. A new mount starts with a new kernel cache.
Kernel hits do not enter the owner or increment its payload hit counters.
In the [scoped reader reclaim test](../validation/mounted-ram-admission/README.md#measure-retention-after-reader-cgroup-reclaim),
the retained owner copies served the repeat reads after Linux reclaimed
the file pages. The test did not reclaim the owner's memory or change
admission. In the [shared-threshold test](../validation/mounted-ram-admission/README.md#compare-retention-under-a-shared-memory-threshold),
retention pushed the reader and owner into reclaim while bypass let
Linux keep the working set. Retention slowed the reads even though the
owner served the refills from its cache. The [clean payload shedding trial](../validation/mounted-ram-admission/README.md#shed-clean-owner-payload-after-priming)
found that dropping owner copies stopped repeat reclaim on that fixture.
It did not recover time already spent priming or refilling Linux pages.
Account for both residency and transition cost before changing admission.
In the [early admission trial](../validation/mounted-ram-admission/README.md#compare-early-owner-payload-admission),
waiting for a second completed owner read kept Linux's copy resident
under shared pressure. After independent reader reclaim, the owner
needed an extra cold pass before it could serve hits. A fixed byte cap
avoided shared reclaim but did not serve hits under repeated independent
reclaim on the same scan. The [mixed demand trial](../validation/mounted-ram-admission/README.md#mix-hot-files-with-a-returning-scan)
kept first-touch scan files out of the owner cache but admitted them
on their second owner read. That restored shared reclaim even though
the hot set still hit. In the [owner trace](../validation/mounted-ram-admission/README.md#count-intervening-files-at-the-owner),
a scan that reversed direction produced short returns too. Neither a
single return nor a fixed revisit distance alone identifies hot reuse.

Select this policy at import. Opening one file read-only, setting a
dataset property or disabling writes later does not establish a fixed
view for the entire mount. Keep the existing daemon generation checks
on writable imports and on reads after kernel eviction. Leave strict
and direct I/O, writeback policy, cluster mounts and attached datasets
unchanged. Check exact bytes across a writable reimport, overwrite and
truncate before relying on a reduction in owner reads.

### Preserve fixed import policy when the managed root remounts

The original adapter selects the fixed read-only import policy from the
local Pool import, not from an individual carrier requesting read-only
access. Keep that decision with the managed root coherency profile.
After a successful root close, a new root carrier remains eligible for
that policy on the same import. Its kernel cache still starts empty.
Do not infer fixed authority from the effective mode in the owner
manifest: an otherwise mutable import can open a read-only carrier.
Child carriers and offline snapshot exports retain their existing rules.
Use the same existing adapter selector, with no change to the open
checks, forced direct I/O, or the separately admitted manifest slot.

Warm the initial and replacement read-only root on the same Pool UUID.
Check exact bytes and zero owner READs across buffered reopens in both
cases. Change the data through a writable import, then verify both its
ordinary root and its read-only replacement continue to send owner
reads. Check the changed bytes after a fresh read-only import. Count
removed requests separately from throughput; this repair does not
qualify the broader performance path.

### Keep fixed reopen authority when comparing carriers

The [four-carrier comparison][fixed warm comparison] found that a warm
fixed root already avoids daemon payload reads but still sends `OPEN`
and `RELEASE`. In the host adapter, `dispatch_open_entry` validates
flags, checks inode mode and ACL, opens the engine inode, and registers
its handle and inode reference. A cold `READ` resolves that handle
before it can probe the cache or refill. `RELEASE` retires the handle
and handles last-close cleanup. Read-only import fixes the data view,
not the caller's authority or the lifetime of the kernel's pages.

Keep explicit FUSE opens. [Linux 7.0 no-open mode][linux no-open] is a
connection-wide transition after an `ENOSYS` reply. Subsequent regular
opens use handle zero and `FOPEN_KEEP_CACHE` instead of per-open reply
flags, and the kernel suppresses `RELEASE`. This is not a switch for
individual warm buffered opens. TideFS would lose its handle on a cold
refill, and could no longer choose its existing direct-I/O or `NOFLUSH`
flags per open. Do not synthesize a handle for zero or treat a cached
page as permission. A backing file for [FUSE passthrough][linux passthrough] would still
require an `OPEN` reply and a separate verified source of the bytes.

The [matched native comparison][native reopen comparison] used one
exclusively held singleton and a read-only mount for each carrier. The
ordinary native VFS serves buffered reads without the FUSE open and
release round trips. It led on both warm metrics in 15 of 16 pairs, but
import and mount took about four times as long. Neither carrier read the
virtual member during either timed read pass. This does not justify a
default carrier change or a general cold-start improvement. The
[startup split][native reopen startup] places most of the delay in the
filesystem mount call. The [phase profile][native reopen phase profile]
places 90–96% of that call in envelope verification and namespace load
on the clean singleton. Pool re-admission took about 1% or less.
The [file admission profile][native file admission profile] put most of
the envelope cost in selected-file member reads, not in rebuilding inode
and directory structure. The [whole-frame trial][native selected frame trial]
cut member-read calls without a repeatable mount or read speedup. Keep
the existing admission checks and split reader for larger frames. The
[digest profile][native mount digest profile] found that the immutable
object digest alone accounted for 4.2% of mount time. Keep that check.
The [virtual block comparison][native mount block comparison] observed
one outstanding read at a time and lower mount latency with the same
image on RAM backing. [Selected-body read-ahead][native mount prefetch]
now lets Linux combine the block reads for one body before TideFS checks
it. The hint supplies no authorization or verified bytes. Mount still
depends on the same selected records and the held member, and may fall
back to demand reads if Linux does not honor the hint. The [first-pass
comparison][native first pass endpoint] still favors FUSE through the
first verified pass on the mixed singleton. The native mount gain does
not justify changing the default carrier.

Keep the [FUSE authority check][fixed authority check] and the
[native admission and damage checks][ordinary native validation]. The
ordinary native reader refuses inode ACLs and does not support `mmap`.
Compare supported Unix-mode access on both carriers and test ACL refusal
separately. Check reader access and `EACCES` with warm pages, `EROFS`,
exclusive ownership, exact EOF, and unchanged media. The
[targeted clean-page discard check][fixed page discard] verifies FUSE
page residency; native success after advice is a byte check, not a
verified cache miss. This read-only comparison does not qualify native
writable inode lifetime.

Before timing, record carrier identity and verify that neither fell back
to the other. Compare the same 32-file warm reopen workload and the
first cold pass, rotating carrier order. Count application time and
owner activity separately. Record cache residency where the carrier
exposes it, guest steal, mount cost, and cold verification cost. Report
cold results separately instead of hiding cost in import or warmup.
On a small host, a warm result must not depend on retaining the entire
namespace or pinning arbitrary file payloads. At higher concurrency,
check whether dentry validation and engine opens serialize progress.
Reject the change in carrier if correctness differs or the warm result
cannot improve repeatably without worsening cold progress. Qualify
against the native references before claiming parity.

Measure whether the native mount cost pays back over repeated verified
passes before changing either carrier. Start at import and report total
time through each complete pass, including the first. Compare the same
sealed mixed-size image, kernel, and virtual member on FUSE and native
with the shipped read-ahead. Keep separate results for resident repeats
and repeats after clean file-page discard. Confirm discard with a
carrier-appropriate observation or label residency unknown; a successful
advice call alone does not establish a miss. Count virtual member reads
and FUSE owner hits separately from application reads. Check exact bytes,
holes, EOF, exclusive custody, and the unchanged member digest.

Keep FUSE as the default. A shorter warm pass alone does not establish
payback. Require the total to cross over within the measured sequence
in both carrier orders. A crossover in the resident sequence alone
qualifies only that case. Neither sequence substitutes for a matched
OpenZFS or CephFS comparison.

[fixed warm comparison]: ../validation/owner-cache-scan/README.md#compare-fixed-warm-reopens-against-openzfs-and-cephfs
[fixed authority check]: ../validation/owner-cache-scan/README.md#check-fixed-reopen-authority
[linux no-open]: https://github.com/torvalds/linux/blob/v7.0/fs/fuse/file.c
[linux passthrough]: https://docs.kernel.org/6.18/filesystems/fuse/fuse-passthrough.html
[fixed page discard]: ../validation/owner-cache-scan/README.md#check-fixed-reopens-after-clean-linux-page-discard
[native reopen comparison]: ../validation/owner-cache-scan/README.md#compare-native-and-fuse-read-only-reopens
[native reopen startup]: ../validation/owner-cache-scan/README.md#separate-native-pool-import-from-filesystem-mount
[native reopen phase profile]: ../validation/owner-cache-scan/README.md#profile-clean-native-filesystem-mount
[native file admission profile]: ../validation/owner-cache-scan/README.md#separate-file-admission-from-namespace-reconstruction
[native selected frame trial]: ../validation/owner-cache-scan/README.md#test-one-transfer-per-selected-content-frame
[native mount digest profile]: ../validation/owner-cache-scan/README.md#measure-digest-cost-on-clean-native-mount
[native mount block comparison]: ../validation/owner-cache-scan/README.md#measure-virtual-block-reads-during-clean-native-mount
[native mount prefetch]: ../validation/owner-cache-scan/README.md#read-ahead-selected-bodies-during-clean-native-mount
[native first pass endpoint]: ../validation/owner-cache-scan/README.md#compare-startup-through-the-first-verified-pass
[ordinary native validation]: ../validation/ordinary-native-vfs/README.md#ordinary-native-vfs-root-admission

### Reopen on an offline Linux snapshot export

The export holds the exclusive read-only Pool claim through unmount and
uses one retained snapshot projection. Buffered read-only file opens can
request `FOPEN_KEEP_CACHE` after authorization. Do not select this policy
for a writable sibling or guest, or use it to change direct reads,
metadata lifetimes, or lock ownership. `RELEASE` still retires daemon
copies according to the existing policy. Linux pages are neither Pool
resident bytes nor owner hits. Each new snapshot mount starts with a
separate kernel view.

### Borrow the directory kind before capturing a listing page

The owner checks the opened inode before taking a directory read view.
Use the kind from the same inode lookup and admission path without
cloning the record. Buffered writes can change the visible size, but
the kind check does not need that size or any xattrs. Keep the handle
and parent checks, the immutable page view, and its cookies. This
change saves a copy on an owner request; it does not retain extra
records or give the listing worker another authority.

### Reuse a completed listing on a fixed Linux import

A successful directory open on a fixed local read-only import can request
kernel listing retention with FUSE 7.28 or later. Use `FOPEN_CACHE_DIR`
to collect entries through EOF and `FOPEN_KEEP_CACHE` to keep those pages
across opens. Linux can reclaim them and request the listing again. The
owner makes the same permission decision and allocates and releases the
same directory handle on every open. Reusing directory entry bytes does not
refresh attributes or create lookup references.

Use the existing fixed host gate: no guest transport, strict or writeback
mode, writable import, snapshot export, or attached dataset. A new mount
starts with a new cache. The retained pages are kernel-managed memory, not
Pool-owned resident bytes or owner cache hits. Verify exact rows and seek
cookies, a warm private listing refused to another user, and a writable
rename followed by a fresh read-only import.

### Keep adaptive directory-plus negotiation

A fixed buffered trial withheld `READDIRPLUS_AUTO` but kept
`DO_READDIRPLUS`. Linux requested plus for all nine directory pages,
yet issued the same per-child lookups and attribute requests as with
adaptive plus. The bigger replies made the first names-only listing
slower. Keep the existing negotiation. Before trying another page
policy, establish which child entries the kernel accepts and why a
subsequent attribute query still needs the owner.

### Separate plus reply lifetimes from page negotiation

A [mounted wire capture](../validation/local-read-progress/README.md#check-child-lifetimes-in-directory-plus-replies)
shows that the buffered fixed-root plus reply carries the child inode,
generation, and attributes with zero name and attribute lifetimes. The
ordinary lookup of that child gives its name five seconds and leaves
attributes for `GETATTR`. This explains why adding plus pages alone
need not make those rows reusable by the following stat.

On a fixed buffered Linux import, a real plus child now uses the
positive name lifetime from lookup and the attribute lifetime and
projection from `GETATTR`. Synthetic dot entries keep their old
lifetimes. The import owns a fixed view; writable, strict, and guest
mounts keep their existing reply policy. The extra retention is in
Linux, not a new Pool cache or a grant from the inode budget.

Keep adaptive page selection, the directory open permission check,
and lookup references for delivered rows. The mounted check verifies
that a child stat can use the plus reply without its own requests. An
export followed by a writable edit and reimport observes the changed
name, mode, size, and data.

### Close a clean reader without a synchronous flush

At `tidefs/tidefs@f267c41c9`, an open, read and close can hit in Linux
but still wait for the owner on every close, including each duplicate.
A fixed read-only local import has no data to flush. Its owner still
uses `FLUSH` to release POSIX locks. Omitting that callback while the
owner holds the locks can strand them until the last `RELEASE`.

For this one import, use the local kernel as the lock authority. Select
both POSIX locks and `flock` at mount time, before any file opens. All
readers of the same inode on this mount, including direct readers,
must use that same authority. Closing any descriptor releases the
process's record locks. A duplicate keeps the open description and its
`flock` alive until the last close. This depends on the single local
mount and its fixed view. It doesn't coordinate locks across imports.

Require a Linux kernel offering FUSE 7.35 or later, `noatime`, buffered
mount policy and no writeback. Keep the existing binding's INIT reply
version and other capabilities. Request `FOPEN_NOFLUSH` only on the
read-only opens that qualify to keep pages. Exclude guest, attached,
cluster, snapshot and writable imports. Keep direct I/O flushes and
explicit syncs. Never skip final `RELEASE`. A kernel that still calls
`FLUSH` gets the ordinary handler. A failed initialization establishes
no open policy.

Compare the release CLI with the previous close policy and OpenZFS on
warm reopens. Reject a missing conflict, a lock that outlives its owner,
changed bytes or times, a missing final release, or fewer flushes on
writable reimport. Check callback counts separately from throughput.
The change removes a round trip, not the cost of open and release. It
adds no per-file allocation, lock or copy.

### Check for open writers only when they affect page retention

At `tidefs/tidefs@db8571b47` the adapter inspected all live handles
before replying to `OPEN`, even on a fixed read-only import. Keep the
same page retention decision. On a buffered writeback reader, check for
a writer only if the owner would otherwise drop pages for an access
time update. For relatime, that means an update is pending. For other
policies, use the existing active read-atime test. Stop at the first
writable handle on the requested inode. Hold the handle table lock
through the decision and registration, as before.

Direct I/O never requests `FOPEN_KEEP_CACHE`. Outside writeback, use
the fixed import rule without consulting writers or pending updates. Leave
exclusive creation, permission checks, write dispatch and last-close
handling unchanged. Compare reopens with thousands of held handles.
Check that a writeback reader still keeps pages for a live writer.

### Drop inactive mmap invalidation rows at last close

The adapter registers an inode for mmap invalidation at open. The
existing last-close decision deactivates the row, but retaining that
inactive row makes the table grow with the number of files visited.
Remove the row under the same registry lock. A later open installs the
supplied generation, just as reactivating an old row did. The feed
still ignores inactive or absent inodes, and sends notifications only
for a newer generation of an active inode. An invalidation selected
before deregistration still follows the existing notification path.
Do not change handle lifetimes, stat counters, or the conditions for
calling deregister.

Check distinct closed files and a file with two open handles on the
adapter path. Verify that only the surviving inode occupies the table
and that a higher generation still invalidates it. The model in
`MmapRegistrationRetirement.v` checks this state substitution, not
Linux mmap lifetime or notification delivery.

### Check exclusive flags before locking the open table

Only an open carrying both `O_CREAT` and `O_EXCL` can be refused by the
adapter's existing-handle check. Test those flags before taking the
handle-table lock. Exclusive opens still reject a matching handle at
the same point. Ordinary opens proceed to live inode and ACL checks
without waiting for a table they do not need yet. Successful opens
still register under the existing lock before replying. This does not
cache authorization or change the page retention decision.

### Publish an open handle with its inode reference

Install the handle, its reply flags, and the inode's open reference
under one adapter table lock. Otherwise, a table observer can find
an open handle before the inode has a reference to defer unlink.
An unnamed file starts with a pending last-close invalidation; a new
ordinary reference preserves that bit. Emit the existing lifecycle
observation after releasing the table lock. Leave the engine open,
permission checks, and last-close rules unchanged. This changes only
publication within the adapter table, not ordering across the engine
and adapter tables.

### Retire a handle with its inode reference

Take one handle-table lock on `RELEASE` after any requested flush.
Capture its existing cache flags, validate and remove the handle, then
consume its inode reference before releasing the table lock. A refused
or unknown handle cannot consume a reference. Keep the existing
writeback fallback, including its no-reference check. Only a removed
last reference can carry a pending unlink. Drop the table lock before
poll cleanup, cache invalidation, and engine release. This does not
move the durability boundary or change either close policy.

### Rule out orphan cleanup before searching unrelated handles

At `tidefs/tidefs@b2d67c0f1`, a warm reopen can avoid both an owner
payload read and a handle scan on `OPEN`. On `RELEASE`, the local engine
still searches all handles for a second reference before checking whether
the file has any names. That makes closing one file cost more as readers
open other files on the same mount.

Keep the engine handle table and the selected dataset's resident inode
record as the two authorities. After validating and removing the handle
and dropping its open read view, try the Pool lock if other handles remain.
Skip the search if the record is absent or still has a link. These are
the same cases in which release already skips finalization. Use an
immutable lookup, without loading a cold inode or revoking other views.
If the lock is busy or the link count is zero, release any guard before
searching. Check the record again before finalizing the last orphan.

This trades a nonblocking Pool lookup on shared files for avoiding a
second index and its memory and update costs on every open. A busy Pool
and a zero-link file can still require a full search. The engine serializes
its own handle operations. Unlink, relink, failed release and recovery use
the existing paths. No persistent state changes.

Compare the whole open, read and close loop with 8,192 readers of another
file on TideFS and OpenZFS. Repeat with readers of the same file to check
the extra lookup. Reject the shortcut if it stalls a shared close behind
the owner, loses the last reader's bytes, leaks an orphan or makes the
common shared-file case consistently slower.

### Reuse the inline sender for warm reopens

At `tidefs/tidefs@073c919c3` the owner could serve every data read from
cache and still allocate a sender for each ordinary request around it.
Wrap the same inline builder for `GETATTR`, `OPEN`, `FLUSH`, `RELEASE`
and other fixed reply types that take the request's own sender. Keep
custom senders, including interrupt cleanup, on their public constructor.
Directory buffers keep their separate sized constructors.

Each request owns a distinct attempt. A failed send consumes its sender.
Dropping an unused reply must report `EIO` for that request alone. Test
deferred replies and compare allocation counts over mounted reopens
without changing the requests or skipping any lock cleanup.

### Keep the read sender in the reply

At `tidefs/tidefs@666af2264`, dispatching a FUSE READ still allocated
one 16-byte sender box on the Linux guest. Keep the cloned request
sender inside the reply instead. It owns its channel reference even if
the filesystem defers the reply. Custom senders still use a box.

The builder takes the sender before calling the transport. If the
transport fails, dropping the builder must not retry the reply. If no
one tried to reply, the drop guard still sends `EIO` for that request.
This change does not alter payload ownership or cache accounting.

### Reuse the host receive buffer for cache hits

At `tidefs/tidefs@922ef4a56`, each nonempty mounted cache hit allocated
and copied a vector before sending the reply. The FUSE host session
already owns a receive buffer that it reuses after dispatch. Split it
at the actual receive length, not a length supplied in the frame.
A hit can use the spare region once. Only the overwritten prefix may
reach the caller. A short reply must not expose the rest of the buffer.

Copy while holding the cache lock. Release it before updating atime or
sending the reply. This lets a sibling evict the cache entry without
waiting for a kernel write or leaving uncharged bytes pinned. Guest
requests, replies that do not fit and callers requiring owned results
keep the existing vector path. Engine reads keep their original vectors.

### Take one pressure snapshot for FUSE admission

At `tidefs/tidefs@0b4fabe90`, FUSE took the governor lock three times
before an ordinary cache hit: once for inode pressure, once for the
operation's category and once for global pressure. Global pressure is
the maximum across all six categories, including the operation's own.
Sample inode and global pressure together. If inode pressure warrants a
prune attempt, release the lock before notifying and check global pressure
again afterward. A callback can free memory or cause another charge.

A snapshot cannot reserve memory. The governor still checks capacity on
admission. Read-only checks precede the snapshot, and the same request
classes can make progress under pressure.

### Build the read caller context only when consumed

At `tidefs/tidefs@d4b99d0a8` the FUSE callback built a group vector
before checking the read handle. For non-root callers it also read the
requesting process's status file. A cached reply on a `noatime` mount
used neither. Defer that work within this request. Do not retain or
share caller identity across requests.

Request admission, classification, handle and flag checks, alignment,
and cache generation checks still precede any hit. On a miss or bypass,
build the full context before entering the engine. A nonempty hit with
an active access-time policy still supplies the caller to that policy.
Resolve groups outside the handle and payload locks. Check lookup counts
in dispatch and compare the same non-root reader before and after the
change. Root reads avoid the process lookup on both builds.

### Validate and copy under one cache guard

At `tidefs/tidefs@35785d331`, a warm owner hit could copy bytes without
entering the filesystem engine. It still took one lock to sample the
range generation and another to copy the payload. A write published its
fence and later removed the entry. A fill could pass its generation
check, then install an already obsolete copy after eviction. The next
read rejected that copy, but the fill still spent cache credit.

Put the existing generations under the mount's read-cache lock. Check
the range and copy a hit under that guard. On a miss, keep the stamped
generation but release the guard before entering the engine. Check the
same range again inside the guard that installs the copy. Publish each
write fence with its payload eviction, and replace the dataset fence
with the cache clear. Keep the existing point where the owner publishes
completed changes, and keep whole-inode fencing for short EOF replies.
Do not take this guard around engine reads, timestamps, writeback page
work or Linux invalidation. Do not combine independent mounts' locks.

This moves the existing tables without changing their bounds. On a busy
mount, cache probes and invalidation still serialize while a hit copies.
A poisoned cache cannot serve or fill. An uncached read still bypasses
both the payload and generation state. Verify overlapping, disjoint,
sparse, and dataset replacement cases and compare warm writable reads
with the previous build. Keep the same payload and history accounting.

### Track fills instead of past writes

At `tidefs/tidefs@dd7590edf`, each completed write evicts the entire
inode's read copy under the mount-cache guard. The retained per-inode
and per-range generation maps do not permit any surviving resident copy.
They tell a delayed fill whether a write happened while the guard was
unlocked. The maps grow with touched inodes, including inodes with no
read copy. The warm probe still looks up a generation on each hit.

Keep up to 16 pending fill slots per mount. Reserve a slot only after
an eligible miss, before entering the engine. A content change removes
that inode's resident bytes and hints and revokes its pending slots. This
includes sparse growth beyond a short EOF read. Revoke all slots when
clearing the mount cache, including on rollback and joined-root detach.
A revoked slot stays occupied until its read finishes or drops it. A late
reply cannot consume another read's slot. A full table bypasses the fill,
not the read. Neighbor writes do not revoke an unrelated inode's slot.
An ordinary close can evict resident bytes under the mount's cache
policy without revoking fills. The last close of an unlinked inode
still revokes them because that inode's data is no longer reachable.

No new engine or transport lock is involved. Keep the existing authority,
write publication point, and whole-file size checks. Warm hits copy only
resident bytes under the existing guard, with no pending slot lookup.
The cache's demand history uses a common tag because exact invalidation
already removes hints for the changed inode. File bytes, table credit,
and cache policy remain under the same Pool budget.

This selects whole-inode revocation over a range list: even writes
outside the requested offset may change EOF, and a delayed fill is
optional. A mount-wide write sequence would also revoke fills on
unrelated inodes. The fixed slots bound write-side work and space; a
mount with more than 16 concurrent candidate misses will lose some fills.
Report pressure, revocations and outstanding slots in the Pool's cache
status. Reject this design if stale admission is possible, if unrelated
writes or a failed rollback revoke live fills, or if the ordinary
writable owner read path stalls under a full table. Use mutation and
rollback witnesses, matched owner reads against the previous build and
OpenZFS, and label any concurrency ceiling observed only in a unit test.

### Refresh resident read copies after a bounded overwrite

On a local Linux FUSE root, an ordinary buffered write can leave a
complete or packed owner-cache entry in place. Require a fully
accepted write within the initially observed file size. Recheck that
size and the file kind under the same owner lock that covers the write
and cache publication. A changed size or failed recheck disables refresh;
it does not turn an otherwise valid write into an error. Exclude append,
direct I/O, writeback, strict mode, guest transport, attached datasets,
and block-volume mirrors.

For a complete file, replace the accepted subrange in place for writes
up to 16 KiB, and require the entire write to fit the cached extent.
Leave the file's cached length unchanged. An incomplete layout with an
EOF tail still takes the eviction path.

For a packed cluster, intersect the write with the separate header, if
present, and with occupied bitmap slots, not the cluster's span. For
writes up to 16 KiB, copy only the intersections. A larger overlapping
write evicts the whole entry. A disjoint write keeps the entry without a
payload copy, regardless of size. The refresh does not change the cache
charge, layout, or which ranges can be served.

Refresh under the existing cache lock at the write publication point.
Revoke pending fills and discard the inode's demand history even when
the resident entry survives. Refresh allocates nothing and changes
neither the cache charge nor kernel page policy. Uncertain writes,
size changes, and dataset replacement keep their invalidation rules.

`window_refreshes` counts writes that copy at least one resident byte.
`window_refresh_bytes` counts only the bytes copied, including bytes
whose values match the old copy. The counters exclude disjoint writes,
whole-entry invalidation, and cache fills. `file_refreshes` and
`file_refresh_bytes` count the corresponding work for complete files.
All four counters saturate at the maximum unsigned 64-bit value and
follow the Pool's activity-since-import lifetime.

### Keep a complete read copy after a bounded hole punch

A successful `PUNCH_HOLE | KEEP_SIZE` changes bytes in the selected range
without moving EOF. On the ordinary writable Linux FUSE root with `noatime`,
keep a complete owner read copy for an in-file punch of at most 16 KiB.
Use the visible file kind and size obtained under the engine lock and match
the entire cached extent to that size. On success, zero the bounded slice
and revoke pending fills while publication still holds the engine lock.
The cache reuses its allocation and clears demand history. Count the
bytes zeroed in `file_refresh_bytes`. Keep dirty-mirror reconciliation,
attribute invalidation, and kernel page invalidation on their existing paths.

Use the existing eviction policy for incomplete copies, ranges beyond EOF,
larger punches, and unsupported carriers. Failed punches do not refresh.
Keep writeback, handles opened for direct I/O, attached filesystems,
guest transport, and block mirrors out of scope. An old kernel page is not authority for this refresh;
the engine must have accepted the punch first.

`CachedWholeFileRead.v` checks unchanged EOF, exact zeroes, unchanged
surrounding bytes, and refusal of a size mismatch. On mounted FUSE, compare
held reads after an alias punch against eviction and refill, check a
still-open shared mapping without page-drop advice, and verify exact files
after reimport. Include beyond-EOF and oversized controls. Do not retain a
copy if the engine cannot prove the same bounded range or the mounted
control changes bytes outside it.

### Carry visible EOF with the owner read

At `tidefs/tidefs@e33e1a1de`, a miss at offset zero needs both the
bytes and visible file size. A full-size reply may be a prefix rather
than an entire file. The adapter reads the bytes, then takes the
engine lock for `getattr`. A fill ticket already guards against
intervening writes and dataset replacement. The second call still
reacquires the owner and projects attributes that admission does not use.

Return the visible size from the inode record that the local buffered
read uses to clip and overlay its bytes. The buffer may extend past
committed EOF; use its live size rather than a separate committed
record. A read-result size does not bypass the fill ticket. No size is
inferred from a successful read length. Engines that do not return a
size, and separate block-volume reads, keep the existing size fallback.
Timestamp handling stays with the same read. Warm hits do not request
size. Offset reads still admit only a repeated full window.

This change does not add worker queues or change directory or FUSE
receive scheduling. The exact size will be useful if a future detached
read returns a view-specific admission result. Reject this slice if a
partial prefix can become a whole-file entry, visible buffered EOF
changes, fallback engines lose fills, or sparse extension or rollback
permits stale admission. Use local engine and adapter fixtures for the
size witnesses, and mounted cold fills and warm hits against the prior
build and OpenZFS for the performance comparison.

### Keep buffered hits moving during a fixed member read

At `tidefs/tidefs@aa6da6978`, the ordinary FUSE session reads one
request at a time. Even a direct read that pins its member view without
holding the Pool mutex still holds up the next request on that mount.
A buffered owner-cache hit on an already-open file needs neither the
member nor the engine. Let it run while a cold direct read waits.

Use the existing pinned open view for an explicit, aligned `O_DIRECT`
read on a fixed read-only local Linux import. Require the store itself
to be read-only and refuse guest, strict, attached, clustered and
writeback paths. Admission checks the live inode/handle incarnation and
captures its member generation before dispatch. The member plan uses
the existing receipt, length and integrity checks. Direct replies do
not install kernel or daemon payload caches. A late reply for an
admitted read retains its own view; it cannot bind a new handle.

A direct read uses the pending job slot alone. It uses the existing
Pool read workers and optional host worker credit. Credit must be configured at
both levels and leave headroom. Fall back inline on refusal or no view;
a worker that cannot use a pinned plan drops the pin and takes the
existing guarded member path. Workers do not hold the adapter engine
lock. Teardown drains the reply before releasing the mounted engine.
Do not add an executor per mount or a queue on credit refusal. Saturated
or unsupported carriers keep their serial behavior.

The first release gate is an actual same-mount Linux read: hold a
payload read on one file while a second descriptor with warm daemon
bytes drops its kernel page and reads. Compare the same baseline mount,
with and without host credit. Check exact bytes, the absence of an early
direct reply, fallback, and export/reopen. Use a matched OpenZFS volume
or filesystem only where the direct/no-cache and hold boundaries match;
report this stall witness as progress, not parity or throughput.

### Keep one outstanding direct reply per FUSE mount

Using the existing second slot let two fixed host direct reads wait on
member transfers without blocking unrelated owner-cache hits and xattr
lookups. It also sent nearly every request from two unheld direct
readers through workers, rather than letting one run inline. Both
[matched runs](../validation/local-read-progress/README.md#compare-a-second-fixed-direct-reply-slot)
measured lower throughput and higher p95 with two readers. The tests
do not isolate the cause of the timing difference. Keep the single
direct slot and leave the two buffered slots unchanged.

### Keep fixed buffered misses off the FUSE dispatcher

Probe the daemon cache first. An eligible large buffered miss on a
fixed local Linux read-only import can use the existing pinned worker.
It must have a clean view, worker credit, and one of the mount's two
pending reply slots. Both slots can be occupied only by fixed buffered
reads. Each worker returns the bytes and EOF from the same view and
carries the existing fill ticket. A revoked ticket cannot install a copy.
The Pool reports the number of pending workers. Closing a handle waits
for its own replies; unmount drains both slots. Writable buffered reads
stay inline.

### Fence the destination cache at FUSE range-copy publication

A positive engine copy result invalidates the destination daemon read
copy, its outstanding fill tickets, and local attributes before the
adapter releases the engine lock. On a zero-byte or rejected copy,
keep those caches. Follow the same rule for registered and fallback
handles. Leave dirty-page reconciliation, kernel notifications, and
the final reply unchanged. They do not determine whether the old
daemon copy remains usable.

Inject a dirty-mirror reopen error after the copy and check that the
next read returns the copied bytes. Check that the old fill cannot
reinstall and that the source remains cached. Use a mounted successful
copy to compare live bytes and cache counters with the previous build.

### Fence the daemon cache at FUSE resize publication

FUSE SETATTR can publish a file size, then fail while reconciling
writeback state or applying other attributes. Fence the inode's daemon
read cache and pending fills as soon as the engine reports a changed
size, before those later steps and before dropping the engine lock.
Invalidate local attributes at the same point. Keep the existing dirty
range cleanup and write-page invalidation order. Do not send a kernel
page invalidation from the resize request: the kernel still owns its
page transition.

Test a rejected size change, then a published nonzero shrink and a
sparse extension followed by metadata errors. The test must check
resident bytes, pending fills, an unrelated inode, and the next read
through EOF. Check a successful resize on the mounted FUSE path as
well. This does not change raw allocation, durability, or kernel
behavior on a failed SETATTR reply.

### Keep clean daemon copies across writable close

A linked local buffered file with no pending dirty ownership does not
need a cache refill merely because its writable descriptor closed.
Keep an existing daemon copy after successful release on the Linux
local noatime path without writeback caching. Do not retain kernel
pages or admit a copy at close. Check dirtiness under the inode's
existing write reconciliation guard. A failed or uncertain flush
invalidates that inode's derived data and pending fills. A dirty
close, failed release, direct or truncating open, and orphan cleanup
keep the conservative path. Writes and resize keep their existing
publication rules. A small synced overwrite can retain the refreshed
copy. Resize cannot preserve an old EOF.

Compare the next read after confirmed FUSE release on writable mounts.
Check clean and dirty close, synced overwrite, resize, exact reopen
bytes, and durability after read-only reimport. Do not infer changed
kernel caching, durability, or cross-filesystem parity from an owner hit.

### Revalidate a writable mount's pinned read at completion

The fixed-view worker can also serve explicit `O_DIRECT` reads on a
writable `noatime` Linux root mount with no kernel writeback. It still
requires the clean open view, the exact member receipts, and optional
worker credit. The FUSE session retains the handle until completion.
The worker must not take the adapter engine lock or submit a second job
while it holds the credit.

After reading, check the exact open view and handle generation under
the selected Pool owner. A write, truncate, reclaim, or root replacement
can withdraw the view. If it is gone, discard the worker result, including
any error from that predecessor, and read the current file under the same
owner, including dirty bytes and the live EOF. A refused member plan uses
that guarded path too. The inode number cannot be reused by rollback,
which preserves the allocation high-water mark. No direct reply installs
payload in either cache. Export drains the job before the session drops
its engine.

Test the mounted worker with a buffered hit, independent file sync, and
a same-file edit during the hold. Require exact replacement bytes after
withdrawal and exact data after export and reimport. A missing credit or
view must leave the request inline. If a disjoint durable operation must
wait for worker credit, or if an edit can leak an obsolete reply from a
withdrawn view, leave writable mounts serial.

### Dispatch a pinned read on a writable child mount

At `tidefs/tidefs@dcaf78833`, a writable Linux child already has
noatime, scoped open views and the shared Pool worker budget. But the
root-only worker gate keeps its FUSE receiver waiting for direct I/O.
Allow a writable child to dispatch against the already-selected dataset
and its existing member view. Keep the saved direct handle, worker and
raw pin limits, and one pending job per FUSE session.

Use the child's keyspace for every payload lookup. After releasing the
raw pin, reselect the same child under the Pool owner and accept the
result only while the exact view and handle generation remain current.
An edit, replacement, or other withdrawal takes the current child's
guarded read path. A read-only child of a writable Pool is not a fixed
view and stays inline. The first implementation read the child's
manifest afresh; retained manifests now use the same dataset-scoped
budget and observations as the root.

Test the mounted child during a held member read, with a warm read on
the same child, an overwrite that withdraws the view, and a file with
the same name in a sibling. Check live Pool and child worker counters,
zero-credit refusal, and exact bytes after unmount and reimport. Do not
claim a throughput win from the injected hold.

### Rebuild a withdrawn direct-read view on demand

At `tidefs/tidefs@07fecf5de`, a writable direct handle can keep
falling back after its clean open view is withdrawn. In a no-fault
mixed run, 287 of 1,024 eligible reads used the worker. A separate
long-lived handle stayed inline; reopening it restored worker dispatch
until the view was lost again.

When a writable request has optional worker credit but no pinnable
view, use the already selected owner to try the same publication and
byte budget as `open`. Recheck the live descriptor binding and the
file's current clean state. Dirty data, an uncertain publication, space
refusal, and unavailable raw pins still take the original inline path.
Do not overwrite a populated view or retry a loop. Detached completion
still compares the exact new view and handle before returning bytes.

Check that the same descriptor reads dirty changes inline, then can
use a worker after sync without reopening. Compare the sustained
no-fault workload with the prior build, with unchanged admission
limits, and report how many calls stayed inline. A measured change in
the worker fraction does not by itself establish a throughput gain.

### Retain a small manifest on the pinned direct-read worker path

At `tidefs/tidefs@eb172a132`, a mounted direct read fetches and verifies
its manifest receipt and bytes before selecting payloads. A positioned
read trace shows the same manifest frame fetched throughout a batch of
aligned requests on one open file. The trace is not a timing baseline.

Keep one verified manifest of at most 32 KiB on each existing charged
open view. The open view still owns the file identity and raw source.
A new raw pin must match the exact indexed manifest and receipt locations
from the observation that filled the cache. A change to either location
forces a fresh observation. The worker validates the manifest window
and all requested payload receipts and checksums as before. The cache
holds no chunk bytes and grants no placement or mutation authority.

Charge retained capacity to the dataset's existing `InodeState` budget.
Budget refusal and large manifests keep the ordinary fetch path. A
withdrawn view cannot serve new requests; a worker that already owns it
keeps the charge until it releases the view. A revalidated mutable reply
still uses the current guarded inode if its view was withdrawn. The cache
can delay detection of a physical fault in an unchanged manifest until a
fresh read, eviction, or scrub. It does not change scrub reads.

Require a mounted repeat-read check that observes less member I/O with
exact replies. Check removal of stale metadata after an overwrite. Use
the established no-fault mixed workload to measure the effect on the
carrier. Do not trade unread payload corruption for a benchmark gain.

### Reuse the pinned manifest for fixed buffered reads

The fixed buffered worker introduced in `tidefs/tidefs@84f7390f3`
reads the manifest on each admitted request. The inline buffered read
already reuses a verified manifest, but it does not serve the worker.
Use the existing pinned open view's manifest slot for both kinds of
worker read. Match the current payload and receipt locations under the
pin, use the same entry cap and Pool/dataset credit, and keep
checking the requested chunks. The worker's exact buffered EOF and fill
ticket rules stay in force. The writable buffered path does not change.
The existing `mounted_direct_manifest_cache` JSON field and the text
`pinned manifest cache` row report both worker modes. `size_bypasses`
counts usable verified manifests whose buffer capacity exceeds the slot
limit. `budget_refusals` counts usable manifests with a current stamp
that fail the Pool governor's retention charge. Both counters count
misses, not distinct files or I/O errors. Their sum need not equal
misses: a miss may fill the cache or fail without reaching admission.
Pool counters last until import ends. Dataset rows follow the attachment.

Do not create a second cache or hold the Pool owner across worker I/O.
Reject the change if the buffered worker still reads the same manifest
on consecutive eligible requests, exceeds its existing credit, changes
returned bytes, or retains an entry after the last open binding leaves.
Compare the ordinary read stream, but do not infer a throughput gain
from fewer member reads.

### Seek within a validated pinned manifest trial

The [trial](../validation/local-read-progress/README.md#test-seeking-within-pinned-manifests)
used a lower-bound seek on the immutable buffer after full validation
and a fresh match on both stamped locations. The memory limits and
independent member verification stayed unchanged. The mounted pairs
did not establish a gain. Keep the existing manifest lookup.

### Fetch a pinned chunk without moving its payload

The contiguous trial reduced worker read syscalls but did not improve
mixed reads; it also moved every verified payload. The pinned worker
uses vectored transfers for indexed payloads of 32–256 KiB. Read a
selected chunk's header and tail into two
buffers, in one Linux positioned vectored transfer. Derive their lengths
from the held index. Leave the verified payload in its original buffer.

Keep the same raw header decoder, payload and footer verifier, current
indexed identity and both placement receipt checks. A short transfer
or syscall error uses the split reader. A complete invalid frame returns
its verification error. Only the pinned worker uses the new transport;
ordinary detached reads, reclaim, scrub and recovery keep the split path.

Compare exact mounted reads and worker syscalls on the same baseline.
Check a short transfer, a changed frame and an overwrite during the hold.
Reject the transport if the mixed workload shows a repeatable regression.

### Test vectored transport on the ordinary raw read

Reuse the bounded header-and-tail transfer for direct bound raw members
when a strict Pool payload read requests the stored checksum. Keep both
receipt observations, all frame checks and the Pool placement digest.
The inode and its manifest still decide whether the result serves the
read. Raw append readback, reclaim, scrub and recovery retain their
existing transport. Do not retry a complete but invalid vectored frame;
a short or failed transfer uses the existing split reader.

Compare exact mounted bytes and the same warm-reader and cold-scan
workload in both build orders. Check layout limits, damaged framing,
receipt errors and short-transfer fallback. Do not ship for syscall
count alone or if the scan loses throughput or warm-read latency.

### Reuse the compact checksum from the verified raw frame

Pass the compact checksum from the exact stored frame through the member
batch. The raw verifier has checked it against the returned bytes. Do
not attach it to transformed data or take it from a different read.
The filesystem still compares it with the manifest, then checks the
chunk's exact length and identity. The independent record digests,
placement digest, and receipt observations remain in place.

### Copy plain member frames directly into the reply

Keep the verified raw frame until the range reader has copied its
requested bytes. Borrow the plain payload from that frame instead of
allocating a decoded chunk. Compare the manifest checksum, inode,
version, chunk index and exact length before copying. Use the same
range assembler for sparse zeros and partial chunks. Redirects and
compressed frames still use the ordinary path, and mutable replies
still recheck their open view.

### Reuse a short buffered tail with proof of EOF

A repeated nonzero 4 KiB buffered request can retain a short tail when
the size from that same engine read equals its offset plus returned
length. A short reply alone, or a later size lookup, cannot prove EOF.
Keep the tail in the ordinary Pool and dataset budget. It can shorten a
read only when the read starts within the tail and can use local EOF
knowledge. Whole-inode invalidation revokes pending fills and drops
resident tails, even on a sparse extension beyond the old EOF.

Use a single tail entry per inode. Do not mix it with packed windows or
replace a resident full window with the tail. Direct and unsupported
reads still bypass this admission. Existing window counters include tail
hits, fills, and bytes.

### Retain one full page and a short EOF tail together

A repeated full 4 KiB page before a short tail can use the same inode
entry, regardless of which range filled first. Keep both ranges in file
order. The lower page can use the tail's EOF only when both ranges are
adjacent. A request that crosses an uncached gap still goes to the engine.

Charge the missing range to the same Pool and dataset. If credit or
allocation fails, keep the old range. The pair does not join the normal
packed layouts. If a repeat fills the last full page before the tail in
the same file generation, overwrite the pair's full-page slot in place.
Keep the tail and its charge; no allocation or new budget credit is
needed. Other fills follow ordinary replacement. Inode invalidation
still removes both ranges and revokes pending tickets.

### Keep the preferred window on an overlapping edge refill

Two adjacent 8 KiB windows may hold four pages in one inode entry. If a
same-generation refill starts one 4 KiB page past the start of the upper
window or before the start of the lower window, keep the full window on
that edge if it was the most recently served half. Move two retained
pages within the existing allocation and copy the verified refill into
the other two pages. Discard only the page at the opposite edge. The two
windows stay contiguous and retain the same charge. This does not prove
EOF. Gaps, other widths, and a different generation use normal refill.

When a new whole-file copy needs at most 8 KiB more than the mount can
retain, consider only the last shifted pair. A hit, another fill of the
range's inode, or removal clears the candidate. Keep the two middle pages
and return the minimum number of outer pages needed to admit the file.
A one-page trim keeps both overlapping reads; a two-page trim keeps only
the previously preferred one. Account for table growth and fund the net
charge before changing either copy. If the trim cannot pay the deficit or
funding fails, leave the pair intact for normal replacement.

### Report pinned manifest metadata by Pool

Share the existing capped manifest slot with writable child workers.
Bind the manifest to the child's scoped key and indexed receipt as for
the root. Charge the retained bytes to the dataset from the open view's
admission ticket. Do not change the direct-read worker or reply rules.

Report entries and charged buffer capacity together. An outstanding
worker can retain a withdrawn view; release its gauges when the
entry drops, not when the binding disappears. Keep one statistics row
per live filesystem engine, including empty rows. The carrier joins
before engine detach; after closing its views, remove that dataset's
row. Keep overall Pool activity since import without retaining a row
for each dataset ever mounted. A remount starts a fresh row.

Count a hit when both indexed locations match, a miss when the worker
takes the fetch path, and a fill after budget admission. These are
manifest events, not successful replies. The governor and manifest
report can sample at different times. These bytes count toward the
inode-state budget. Do not add them to its totals.

Check child hits, distinct data in a sibling, slot release and row
removal across unmount, and root behavior. Compare matched member
read syscall counts on the live child path before timing mixed reads.

### Report fixed direct-read dispatch by Pool

For a valid Linux fixed-view direct request, count one disposition near
handoff: admitted to the worker, kept inline because the session is
busy, or kept inline because the engine declined. Keep the total engine
refusal count. Split out the first refusing worker credit check: missing
or unusable configuration, Pool credit, or host credit. A disabled
configured limit also declines credit; the counters are not queue depths
or counts of occupied slots. An unavailable view and unsupported requests
remain in the total. The limits, reserved slot, and inline path do not
change. Invalid carrier handles do not count as dispatch attempts.

Count pending work from handoff until the worker returns a result to the
carrier. Do not retain that gauge in the Pool's retired-mount totals.
Keep the choice and pending gauge under the existing mount-cache lock;
ordinary warmed buffered probes do no additional work. Report the
fields in text and JSON for the Pool and for the mount's dataset. A
mount with no charged payload must still show pending or past fixed
read activity, without claiming resident cache bytes.

### Resolve the read handle and its cache flags together

At `tidefs/tidefs@e737dcb33`, read dispatch took the handle-table lock
twice before probing the daemon cache. If release removed the entry
between lookups, the second lookup could lose the direct-I/O flag.
Resolve the engine handle, inode check, request lock owner and FUSE
flags from one table entry. Drop the lock before planning the read.
A missing or mismatched entry still fails with `EBADF`. Release after
resolution cannot change the cache decision for that read.

This removes a lookup and lock acquisition. It does not remove a FUSE
round trip. Check direct-I/O bypass, write-only writeback fills, stale
handles and the two-range workload against the previous owner.

### Pending data is not a hole

At `tidefs/tidefs@e737dcb33`, the block-volume read path returned 35
zeros for a 35-byte file with a pending data extent. That reply also
matched the size check for a whole-file cache fill. A pending extent
has no finalized block copy. The engine still owns the file bytes.

If any part of a request needs pending data, read the whole request
from the engine, including any short read at EOF. Use the same fallback
for an empty lookup: the default VFS engine supplies no extent metadata.
Keep the existing size and generation checks before caching. Finalized
ranges still use the block volume, with zeros for unwritten extents and
internal holes. Check flushed data at the mapped physical offset.

### Count extra slots separately from replacement

A whole-file return qualifies for expansion after a full cold run, with
a cold queue head, a nonresident inode and 256 to 1,023 resident entries
on a managed mount. Count one `slot_expansions` event after installing
a funded extra copy. If the owner can't prepare the tables or pay for
the slot, count one `slot_fallbacks` event before trying normal
replacement. An ineligible return adds neither event.

Each expansion counts toward `fills`. A fallback can still fill the
cache, so it need not increase `refused_fills`. Saturate both counters
on update and aggregation. Compare Pool and dataset text and JSON for
512 small files and for 512 files that fit only by replacement.

### Pair the whole-file history slots

At `tidefs/tidefs@4757136c7` a cold victim displaced a whole group of
inode numbers 1,024 apart even if most history slots were empty. Use
the same 16 slots as eight pairs. Select a pair by the group number
modulo eight. Put the most recently recorded group first. Keep an
existing group intact when adding a bit. Use a vacant slot before
displacing the older group. Count only the bits displaced by a third
live group. A return or invalidation clears only its exact tag and bit,
without promoting the group. No history lookup runs on a payload hit.

A run of 768 consecutive victims covers at most 13 groups, so no pair
needs a third slot. Compare three runs of 256 files spaced 1,024 inode
numbers apart. On a first scan, only the first two runs need history.
The last 256 files remain resident. Keep the existing eligibility,
funding and generation checks for each returning file.

### Count forgotten file identities

At `tidefs/tidefs@617839b72`, an operator could see how many attempts
to grow the cache failed but could not tell when a collision removed
evidence of reuse before the owner could attempt growth.

When a cold whole-file eviction replaces a history group, add the
number of set bits in the old group to `file_history_losses`. Do not
count ordinary returns, invalidation, resets, or additions to the same
group. This counts identities, not individual collisions or lost hits.
Report the saturating count alongside slot decisions for the active
dataset and the Pool since import. Do not change replacement or charge
for the forgotten files. Test a collision that loses multiple identities
and a full run with no collisions. Check both status formats and reset.

### Pay for returning whole files

At `tidefs/tidefs@b48cc6f7a` the mounted queue replaces one of 256
files even when the Pool has enough credit for another copy and its
tables. A repeated walk of 512 files can miss on each pass.

Keep the 256 slots for first reads. Record cold whole-file victims of
single-slot replacements in 16 fixed groups of 64 inode numbers.
Each group has an exact tag and a membership bitmap. Invalidation clears
the bit even for a nonresident inode.
Clear the history on a reset or when the clock spends chances. The bits
can only propose admission. The owner still reads and validates the
current bytes and generation before offering a complete file.

A short run of cold replacements can come from switching between sets
that each fit. Wait for 256 cold whole-file replacements without a
clock turn that spends chances. Only then use a return to expand. An
interleaved switch otherwise added 29 slots without a steady-state hit
benefit. The counter saturates at 256 and resets with the history.

At `tidefs/tidefs@422578c4c`, a rotation of 1,024 small files could
lose evidence of the first returns before they reached the queue. The
first pass displaces 768 files. For consecutive inode numbers, these span
at most 13 groups, including the two partial groups at the ends. Using
16 groups instead of eight adds 128 bytes of fixed history per cache.
`PayloadSecondChance.two_slots_cover_cold_run` covers this span. More
widely spaced groups can still collide.

Let one returning file buy one extra slot, up to 1,024 resident entries.
Consume its bit on use. Require a cold queue head, local byte room and
Pool credit for both tables and the copy. Never ask a sibling to pay for
an extra slot. If expansion fails, retain ordinary replacement at the
existing count. A removal above 256 also removes that slot. Leave fixed
constructors, partial reads and unmanaged caches at their old limits.

Compare the first scan, return and steady reads on a writable mount.
Check collisions, invalidation, denied expansion and release of the
charged tables. Keep the mixed and all-hot scans as controls.

### Keep new fills behind older survivors

At `tidefs/tidefs@93635040f`, the owner moved entries that spent a
chance to the back of the clock. In an interleaved queue, the older
survivors could land behind files that had just entered. The first
reuse of a new 256-file set then missed 31 times.

For a managed whole-file refill at the entry limit, record the number
of recent fills at the back. After the owner funds the refill and
removes its single victim, the queue ends in those recent fills followed
by the entries that spent a chance. Swap the two runs in place before
appending the new file. Preserve order within each run. Once the clock
reaches a recent fill, start a new run instead. Forget the boundary on
other removals, a different kind of insertion or a reset.

Keep the original victim plan for the entire refill, including when
one large file needs multiple victims. Check that the swap preserves
membership, credit and remaining chances. Check first reuse after both
grouped and interleaved scans, denied growth and sibling removal. Only
the queue of inode numbers moves. Hits need no additional work.

### Protect hot runs in a full mixed queue

At `tidefs/tidefs@da438dc2a`, even one cold entry prevented scan
protection. After the clock passed 224 two-chance entries, 32 cold
slots could turn over twice and exhaust both chances before the end
of a 256-file scan.

At the entry limit, count the two-chance run at the head and the
following run with zero chances. A one-chance entry between the runs
disables mixed protection. Stop counting when the two runs tie. Skip at most the difference, down to zero. A
run of 224 hot entries followed by 32 cold entries thus leaves 64
ordinary admissions in a 256-file scan. The same rule allows two
admissions for each group of seven hot entries and one cold entry.

Set the allowance on the first skip. Hits can't extend it. A repeat
of the last candidate can still compete, and membership changes end
the allowance. A cold head gets no protection. When only bytes are
scarce, keep the all-hot rule: a large incoming file can need several
victims. Check both queue orders, a cold majority and a full switch
to the new set. Do not change the victim order or the credit check.

### Keep a hot set at the byte limit

At `tidefs/tidefs@059740f07` a managed mount with 127 hot files of
128 KiB each could lose the entire set to a scan. The next file and
the tables together exceeded the local byte limit before the mount
reached 256 entries.

Use the projected table size and the incoming file length to decide
whether the fill needs a victim. Protect a fully referenced set at either
limit. Require exact reuse for a whole file that would evict it. An
incoming file that still fits needs no victim. Admit it as usual and
end the scan when membership changes. A file that cannot fit even by
itself does not qualify as a scan bypass.

Compare 127-file scans on a writable mount. Check Pool and dataset
charges, bypass counts and exact reads on the next two passes. Keep
the entry-limit scan and mixed-pressure trim as controls.

### Prepare the payload before spending sibling credit

On a qualified ordinary refill retry, obtain the replacement payload
before asking another mount to donate. Tables are already prepared.
Keep the copy only if the existing checks fund it. A failed allocation
must not inspect or evict a donor or move any of its charge. Reads still
return the authoritative bytes when cache admission fails.

Stage at most one incoming payload for the retry. This is temporary
memory, not a resident charge. Do not copy on a first refusal, a scan
bypass, or an ordinary hit. Keep the existing local refill path, bounded
sibling search, and two-page extension policy. Test injected preparation
failure and an exact retry, and compare the ordinary mounted grant and
its next hit with the previous build.

### Show which dataset receives credit under pressure

At `tidefs/tidefs@2e165d08a`, the donor reports `sibling_evictions`,
but the requester cannot distinguish a first refusal from a failed
retry. Count the decision on the requesting mount when the governor
denies net growth for an ordinary replacement. Classify that decision
once, after pricing local victims and table growth:

- `pressure_deferrals`: no matching refusal in the four recent groups.
- `pressure_retry_failures`: the hint matched but the owner could not
  arrange a transfer. This includes a busy or missing mount inventory.
- `sibling_grants`: one sibling transferred the full growth charge.
  Add that charge to `sibling_grant_bytes`. The donor can release more
  bytes than it transfers. The requester can also replace a local copy.

The first two outcomes count toward `refused_fills`. A scan bypass,
optional table expansion and in-place window extension do not enter
this decision. Leave those counters and the credit policy unchanged.
For example, the mount can refuse growth of a second window because
its own byte limit has too little room. That increments
`window_refused_fills` and `refused_fills`, but does not increment a
sibling-credit counter. The read still returns the verified bytes.
`window_local_room_refusals` counts this specific extension path when
the fallback returns a refusal. It excludes extensions that replace a
partner in place, denials from the Pool governor, and other kinds of
window refusal. Use `pool status POOL --cache-only --json` for the Pool
total and active dataset rows. `--cache-activity-only --json` and its
watch report the Pool total. An older owner omits the field rather
than reporting zero.
Use four saturating 64-bit counters under the existing mount lock, with
no new read-hit work or cross-mount sampling on a miss. Sum active and
retired mounts for Pool status. Compare the receiver's credit with its
charge increase, including a replacement that releases local bytes.
Check that unrelated datasets and scan bypasses report no grants.

### Count skipped scan fills

At `tidefs/tidefs@fbb6603ec`, 256 skipped fills protecting a hot set
looked like 256 failed allocations. Count `scan_bypasses` once when
the owner decides to skip a whole-file fill. Keep the existing
`refused_fills` total. A failed admission that reaches the governor
doesn't increment `scan_bypasses`.

Use the existing per-mount counters and saturating Pool totals. Show
both counts in text and JSON for the Pool and active dataset mounts.
Verify that the first scan adds 256 to each, the next pass adds neither
and reimport resets the counters. Check that the Pool can refuse a
fill for lack of credit without reporting a scan bypass.

### Keep a full hot set through a long cold scan

When every resident entry has two chances and a whole-file fill needs
victims, bypass a first observation. Leave the queue, chances, payload,
and charged tables unchanged. A later request for the same inode,
generation, and length can apply for normal replacement. A bypass
counts in `scan_bypasses` and `refused_fills`, but does not record a
governor refusal or qualify for sibling credit.

Each mount keeps eight fixed bitmaps of 64 inode positions, tagged by
inode group, generation, and exact file length. The history does not allocate
per observation and adds no work to read hits. Keep the first group for up
to 1,024 bypasses and rotate the other seven when full. After that, a
new unmatched request starts another observation epoch. A collision or
expiry can delay admission, but cannot supply reuse evidence. The first
group lets a repeating sparse set make progress when its revisit falls
within an epoch, even if it fills the other groups many times.

An inode invalidation or ordinary cache-evicting close removes only
that inode's evidence. Membership changes, a window trim, and a cache
reset end the observation epoch. Repeated windows and the finite mixed
hot/cold protection keep their own admission rules. Check both resource
limits and a second pass of a different working set without resetting
the mount between passes.

### Protect a mixed set of equal-sized files at the byte limit

The mixed scan allowance also applies below the entry limit when one
complete victim pays for the incoming complete file. Require unchanged
table charge and a positive byte deficit, and check that all residents
are complete files of the incoming width. Reject unequal average weight
before inspecting all layouts. Check the layouts when starting the
allowance, not on each bypass. Membership changes reset the allowance.
A different width or table charge takes the ordinary replacement path.

For the qualifying layout, use the same finite mixed allowance as at
the entry limit: the length of the two-chance head minus the length of
the following zero-chance run, if the head is longer and the run is
nonempty. A hit does not renew the allowance. An immediate repeat of the
same inode, generation, and length takes the admission path. The slice
leaves victim selection, governor accounting, window trims, and sibling
funding unchanged. It does not protect an arbitrary mix of file sizes
or incomplete layouts.

### Bound scan bypasses for a smaller cold tail

Below the entry limit, the ordinary clock can evict several small files
to fund one larger fill. A count of cold entries is not a byte budget.
Keep the existing policy for equal-sized files. Use a separate allowance
when the head consists of equal-width complete files at two chances and
the rest consists of smaller, zero-chance complete files. The hot head
must hold more bytes than the cold tail. An incoming complete file must
be larger than every cold resident and no larger than a hot resident.
Require byte pressure and unchanged table charge.

Bypass at most one resident payload's worth of bytes per allowance.
Charge the full incoming width to that allowance, not to the cache
budget. Reuse the fixed scan history to let a remembered repeat attempt
admission before exhaustion. A hit does not replenish the allowance.
Different eligible widths spend from the same allowance. A width outside
the resident bounds, table growth, or exhaustion takes the ordinary clock
path. Bypass publishes no copy and cannot acquire sibling credit. It
leaves durability and victim selection unchanged. An allowance adds no
history allocation, checks the resident layout once when it starts, and
uses only the fixed history for subsequent bypasses.

Use the mounted unequal-tail comparison to reject the policy if the warm
set still misses, the repeated scan does not take over, or the equal-size
control changes. The model checks the byte bound and repeat transition;
the mounted fixture checks replacement through the actual owner. Scans
longer than the allowance and partial layouts are outside this protection.

### Hand off the cache after a remembered complete-file return

After the smaller-tail allowance is spent, a remembered file of the
same width as the hot head can start a handoff. A narrower remembered
file can attempt admission through the ordinary clock. Require stable
table charge and local funding for the handoff. Existing headroom can
pay part of the incoming width. Let the clock price and remove its usual
victims first. If it passed the old warm head once and removed only cold
tail entries, spend the remaining
chance of that aged head before appending the new copy. Old files then
stand ahead of recent fills during the following refills.

This change touches only the chances of the already aged, equal-width
survivors. It does not change the first refill's victims, keep an extra
copy, or spend sibling credit. It is not a new scan mode or a promise to
protect an old set through repeated scans. Old files can become warm
again on hits. A new inode after exhaustion, forgotten repeat, changed
width, table growth, or nonqualifying victim sequence follows the usual
clock path. Prefer this one-time transition over reordering the queue
at every byte-limited fill.

Reject the transition if the matched smaller-tail workload loses its
first-pass warm hits or cannot hit all the reused scan files immediately
after the return pass. Check that the uniform case and byte charge are
unchanged. Measure the saved refills separately from wall-clock latency.

### Remember different offsets in neighboring files

At `tidefs/tidefs@80cf480cc`, the owner needed separate summary slots
for different offsets, even for one page per file. Keep the 32-inode
bitmap when offsets match. When two single-file histories have the same
width and generation but different interior pages, use one byte per
inode in an aligned group of eleven. Each byte holds the page number
from 1 through 255. Zero marks an empty position, never a header.
Keep the existing representation for headers, longer histories and
starts beyond that range.

Read and clear only the requested position. Drop the slot when all
eleven positions are empty. Count occupied positions in Pool status.
Check the last byte, the first unrepresentable page, writes, different
generations and the same index in another group. Require no payload on
the first pass, the same 256 bytes of summaries and no new work on hits.
Compare the full 32-file rotation with one distinct offset per file.

### Show live read history without charging file data

At `tidefs/tidefs@cd8f95f03`, status reported summary repeats and
replacements but didn't show how many files shared the available space.
Count detailed files, occupied summary slots and the files they represent
at status time. Count a set bit once, an ungrouped slot once and an empty
slot zero times. Add eight slots of physical capacity per sampled mount.
These gauges describe the fixed tables, not permission to retain bytes.

Keep `history` apart from paid payload residency. Group the same sample
under `mount_history` on existing dataset charge rows. The Pool can have
history before any dataset has a charge. Only live mounts contribute.
Check that reading 32 files once shows 28 summarized files and four
detailed files with no payload, that a write drops only the matching
file, and that reimport starts empty. Status must not change demand.

### Show the live Linux FUSE directory cache policy

Use `tidefsctl pool status POOL --json` to read
`kernel_directory_cache`. The live filesystem owner counts initialized
Linux host FUSE mounts in `host_fuse_mounts`. Within that count,
`listing_retention_mounts` counts mounts that offer the fixed directory
open flags, and `plus_child_retention_mounts` counts mounts that offer
positive name and attribute lifetimes for real fixed plus children.
The two policies can differ if Linux does not support listing retention.
The text view reports the same counts.

Sample the policy from the adapter that negotiated it. Publish it on
successful host initialization and withdraw it as the carrier closes.
The Pool sums its own live primary and attached carriers, without
reusing their retired statistics. A Pool without an initialized host
FUSE carrier reports three zeros when it has a live filesystem owner.
Offline and non-FUSE status don't report this section.

The counts describe the policy. They do not measure kernel hits,
resident pages, or Pool memory charges. A strict Pool and a read-only
child attached to a writable Pool do not inherit another import's
fixed reader policy.

### Bound mirror reconciliation after a sparse hole punch

A successful hole punch can request a range far larger than the file.
The local Linux FUSE adapter clears bookkeeping over the whole request,
including allocation beyond EOF. Walking each requested page to find a
resident mirror can take longer than the storage edit. An 8 KiB file
and a 32 GiB punch reached 8,388,608 lookup positions in the pilot.

On an ordinary buffered writable root, the host FUSE session dispatches
one callback at a time. Only that session adds pages to its write mirror;
rollback and cleanup can discard pages, so still recheck each key.
For a punch bigger than the mirror's page capacity, take its resident
keys for that inode and visit only the covered keys in offset order.
This bounds discovery by resident table capacity and allocates no new
index. Keep the existing walk for short ranges, writeback, guest, block
mirrors, and other mutations. Keep the byte patch and dirty decisions,
cache fence, kernel notification, and engine result unchanged.

`SparseMirrorReconciliation.v` checks that the two walks select the same
aligned resident pages under that admission rule and that the byte edit
preserves bytes outside the range. It does not model locking or the
storage transaction. Compare small and large ranges with byte-for-byte
reimport checks, and exercise a partial page with surviving dirty data.
Do not ship if the mounted comparison fails to reduce the large walk or
if either side changes EOF, adjacent bytes, or the cache fence.

### Show the coverage of the Pool read-cache sample

`pool status` shows how many read-cache tables responded and how many it
could not sample without waiting. JSON reports those counts under
`mounted_read_cache.sampling` as `sampled_mounts` and `unavailable_mounts`.
`busy_mounts` is the subset of `unavailable_mounts` whose cache lock
reported contention. A poisoned cache lock counts as unavailable but not
busy. For contention, try another sample; a repeat cannot repair poison.
These counts apply to the live tables the owner reached. They are not an
`owner_busy` refusal from the registry or Pool owner.
It also reports `retired_activity_complete`: whether the owner collected
read activity from each carrier it has closed since import.

Coverage follows the carriers the owner still holds, not the paths you
can see. If an external unmount detaches a path while a descriptor still
holds the FUSE carrier, status can still include its cache and charges.
Once the owner closes the carrier, it releases those charges and keeps
the final activity in the Pool totals since import.

Full and `--cache-only --json` status show the closed-mount contribution
as `mounted_read_cache.retired_activity`. Full text status calls it
`activity from closed mounts`. It starts at zero on each import. A missed
final sample makes the contribution `null`; a busy live cache does not
erase it. The shorter activity-only response reports the combined total
without the separate breakdown.

Detailed read-cache status reports `idle_datasets` as a sorted list of
dataset IDs from the live mount sample. An ID appears if the charge
snapshot has no positive charge for that dataset and the live sample
shows neither read-cache activity nor demand history. An empty list
means no dataset met those conditions. A `null` list means live
sampling was incomplete or unavailable. Full text reports an idle
cache separately from charged and uncharged active rows. Activity-only
status and the watch omit the list. Idle describes the cache sample,
not filesystem traffic that bypasses it or available host memory.

Pool read activity since import requires both complete live coverage
and every retired sample. A missed retirement leaves that total
unavailable until reimport. Current payload residency, read history,
and active dataset activity use only live tables. They remain available
when all live tables respond, even if a retired sample is missing.
If a live table is unavailable, withhold the aggregates rather than
reporting partial sums. Read-cache charges come from the governor and
remain separate. Check `mounted_cache_host_admission` to see whether
the cache can retain data.

For Linux whole-Pool FUSE imports, full, cache-only, and activity-only
status report `mounted_cache_host_bypass_reason`. The reason describes
the import decision, not the current availability of host slots:

- `policy_disabled`: The configured host slot count was zero.
- `slots_busy`: No slot could be locked in the validated nonempty roster.
- `policy_error`: The owner could not read, validate, or lock the policy or
  its slots. Check the owner log for the underlying error.

When no reason applies or is known, the field is `null`. Full text status
shows a separate bypass-reason line when one is known. A slot becoming
free does not change an existing owner's admission state. Query a new
import to see a new decision. Activity-only status and its watch report
both fields from the owner’s startup decision without sampling the
governor. A null activity sample can still carry that decision. An older
owner can omit both fields; absence does not mean bypass or reservation.
Use cache-only status for current byte charges and limits.

### Interpret read-cache hit and miss counts

`mounted_read_cache.activity.hits` and `misses` count owner-cache probes,
not all read requests. Linux can serve warm pages without sending a FUSE
request. A direct read can send a FUSE request and bypass the probe.
Dispatch counters such as `fixed_reads_inline_unavailable` have their own
scope. See the [mounted read counter check](../validation/owner-cache-scan/README.md#distinguish-direct-reads-from-owner-cache-probes)
for the observed counts on ordinary fixed local FUSE. Use complete
samples from the same import for deltas, and do not infer a rate when
there were no probes.

### Identify the import behind cache counters

Use `mounted_read_cache.import_id` with `pool_uuid` to identify a counter
series. The live filesystem owner chooses one random 128-bit identifier
before serving status. It keeps the identifier when carriers attach, drain,
or close, including when no carrier remains. Export removes the live view.
Reimport creates another owner, with a different identifier and new counters.
Full and cache-only JSON share the field; full text labels it `import ID`.

This identifier is not persistent metadata, authorization, a Pool UUID, or
an ordering key. The owner copies it to the runtime manifest so a watch
can pin the series before its first status poll. If entropy is unavailable,
omit the discovery tag, emit `null` in status, and keep serving status.
Standalone block owners and offline status do not gain this cache surface.
The identifier adds no cache lock, read-path work, or I/O on status polls.

Do not derive a counter delta across different imports, across Pools, or
from an absent identifier or activity. Use `sampling` to tell why activity is
unavailable; a partial sample can still identify its import. The
`MountedCacheImportIdentity.v` model assumes distinct IDs and checks the
comparison rule, not random generation. Verify both status formats through
child detach, reattach, last unmount, export, and read-only reimport of two
live Pools. The import identifier must survive every carrier change.

### Read mounted cache stats without a Pool data turn

Full `pool status` needs the data owner for statfs, capacity, and other
projections. A held data turn can therefore refuse a request even when
cache stats are available. For `pool status POOL --cache-only --json`,
use the same named live-owner route and identity checks, but skip the
full status path. Do not query devices, topology, or the data owner.

Try the carrier registry once. Sample each mounted read cache without
waiting and include the captured retirement tally. Release the registry
before taking a single nonblocking governor snapshot. Read-cache
activity and governor charges are separate observations. A busy registry
or governor returns `owner_busy`. A missing live mount sample leaves
activity, residency, and history totals null. A missing retired sample
only leaves the activity since import null. No stale or partial sum
takes its place. A standalone block owner does not have
this mounted read-cache surface.

For both status paths, once a live read-cache table cannot be sampled,
probe the remaining read-cache locks without walking their tables.
Count each success or refusal as before. The earlier failure still
prevents reporting any aggregate. Missing retirement alone does not
trigger this shortcut because complete live gauges remain useful. Keep
GETATTR coverage, the governor snapshot, and foreground reads unchanged.

Test the distinction by holding the data turn, the cache lock, and the
registry in turn. On disposable writable mounts, compare availability
and latency against the full query under the same concurrent read and
scan load. Reject the projection if it needs the data turn, hides lost
coverage, or disagrees with full status at quiescence. Measure CLI
latency separately from the lock boundary; do not infer foreground
read gains from this status change.

### Sample mounted cache counters without walking tables

Use `pool status POOL --cache-activity-only --json` to sample counters for
rates. The query requires a named live filesystem owner. It returns the
Pool identity, the cache import ID, and the same payload counters as
`--cache-only`. `mounted_getattr_cache` reports reply-cache activity and
coverage matching the GETATTR part of full status. It does not report
engine inode ARC activity. Both counter series use `pool_uuid` and
`mounted_read_cache.import_id`. The poll omits gauges, charges, and
per-dataset rows. Full and cache-only status keep their existing shape.

Copy only the activity record under each mount's nonblocking cache lock.
Include each retired tally once and count answered locks after a refusal.
If a mount or retired tally is missing for one cache, only that cache's
total activity is `null`. `mounted_read_cache.retired_activity` shows
the read counters from mounts that closed during this import. It stays
available when a busy live mount prevents a complete total. A `null`
retired tally means the owner could not collect all closed-mount
counters. Older owners omit the field. The total already includes
retired activity, so do not add the two. The read and GETATTR observations
need not describe the same instant. A busy registry still returns
`owner_busy`. Skip the data turn
and the charge ledger. Do not change any read or GETATTR accounting.
Polling cost scales with mounted carriers rather than resident entries.

`MountedReadActivity.v` checks agreement with the full activity projection
for the same samples, refusal of partial sums, and independent coverage.
The mounted coverage check compares both projections through detach,
retirement, and reimport. Keep kernel page hits and direct bypasses out of
the payload hit-rate denominator.

With `--watch-ms`, pin the cache import ID from the exact Pool owner
manifest before polling. If the manifest has no ID, pin the first
validated sample instead. Skip a typed retryable `owner_busy` reply
for Pool status and wait for the next poll at the configured cadence.
The gap produces no JSON line and does not change the pin. A report
must confirm the same Pool and pinned import, even before the first
sample. On Linux, a full owner listener queue also produces a gap.
Other connection failures stop the watch. One-shot status still
returns refusals.

Start one monotonic clock after discovery. A validated watch row records
the time from that origin and the duration of its poll in `cache_watch`.
Neither a skipped poll nor a partial cache observation resets the clock.
Time each reply at the CLI before writing it. This bounds the poll but
does not timestamp the owner's individual counter reads. One-shot JSON
and the owner protocol do not carry the new fields.

The CLI counts skipped polls by reason from the same origin. Only the
retryable Pool status refusal increments `skipped_owner_busy`; only the
Linux full listener queue increments `skipped_queue_full`. A validated
row carries both cumulative counts, even when its cache activity is
null. It does not reset them. A terminal refusal produces no concluding
sample or counts. The counts need no change to the owner request.

### Show buffered manifest charges in cache-only status

Keep one manifest reservation in the Pool governor. Set or clear the
manifest tag in the same governor turn that admits or releases its
existing dataset charge. Use one owned reservation to keep the bytes
charged until the manifest allocation drops. Do not copy the slot state
into a second lock or take the data-owner turn to read it.

Full and cache-only status obtain the breakdown from the same ledger
as the dataset totals. The sum of dataset manifest bytes must equal
the Pool manifest bytes, and those bytes remain part of the existing
read-cache limits, not a second budget. Both outputs report zero when
the slot is uncharged. A busy ledger still returns an unavailable
cache-only response. Mount counters remain a separate observation.

Compare both outputs on a real buffered read, when the slot clears,
and after reimport. Hold the data owner in the adapter test and check
that a charged manifest still appears; hold the governor in the ledger
test and check that cache-only sampling does not wait. Reject separate
locking or any additional read-hit work. This changes neither the
manifest admission policy nor data-path performance qualification.

### Retire the root manifest after carrier join

Only the original managed root on a qualifying read-only import admits
into this buffered manifest slot. Keep its charge while a detached path
still has a draining root carrier: existing handles can still read.
When the root carrier joins, release its manifest alongside its inode
cache, under the Pool data-owner lock. The reservation returns the
charge only after dropping the decoded table. Closing a child leaves
the root reservation intact. Do not clear the slot on path detach or
when polling status; the Pool may stay imported after carrier close.

The mounted check must see equal narrow and full charges before close,
through a refused drain with an exact read on the old handle, and after
a completed close. After the root joins, require zero manifest charge
and no root charge row. Export and reimport to check exact file bytes.

### Copy charges without computing eviction pressure

Mounted cache status needs each dataset key and its positive charge.
Copy those fields under the governor lock, then sort the owned rows
by key after releasing the lock. The narrow query captures its rows,
limits, and host admission under one nonblocking acquisition. Keep
its total equal to the sum of partition charges, not the category
counter, which can include unpartitioned use. Full status can use
the same charge rows. Admission and pressure callers still use their
existing pressure calculations.

Compare the rows against the old pressure projection, including empty
and unpartitioned use. Confirm the lock refusal and mounted JSON fields
through attach, detach, and retirement. Measure the copied projection's
lock time separately from the query and foreground reads.

### Show the coverage of the Pool GETATTR sample

`pool status --json` reports `mounted_inode_cache.getattr_sampling`
next to the GETATTR reply-cache totals. `sampled_mounts` counts live
mounts whose reply cache responded. `unavailable_mounts` counts those
that could not be sampled without waiting. `retired_activity_complete`
reports whether the owner collected the final counters for every mount
it closed during this import. The text view labels these fields
`GETATTR sampling`.

GETATTR reports its own `busy_mounts` subset, using the same rules as
the read cache. `--cache-activity-only --json` exposes both coverage
reports without collecting residency. The added count uses the result
of the existing lock attempt; it adds no work to GETATTR or file reads.

If a live table or retired activity is missing, `getattr` remains null.
Read `mounted_inode_cache.getattr_residency` for the live `entries` and
`table_bytes` gauges. The text view labels them `GETATTR residency`.
A missed retirement does not hide these gauges. If any live reply cache
cannot be sampled, withhold the gauges instead of summing a subset.
An owner with no mounts reports zero residency. Payload sampling,
inode ARC counters, and governor charges stay independent.

### Show counters after the last charge is released

`pool status --json` lists remaining counters for active datasets in
`mounted_read_cache.uncharged_activity`. A dataset already in `datasets`
or `uncharged_history` does not appear there. Use the same governor rows
for all three sections. Show no retained bytes or payload gauges in the
new list. The text view labels these rows `uncharged activity`.

### Show cached allocation-map charges

`pool status --json` reports `allocation_maps` under
`mounted_inode_cache` and its dataset rows. `live_bytes` counts
cached file allocation rows and their hash table. `retained_root_bytes`
counts the cached allocation union and its root list. The text view
labels both gauges `allocation maps`.

These gauges describe memory charges already included in
`retained_bytes`. They don't measure disk allocation, process RSS,
or transient working memory. The owner samples attached filesystems
without traversing the maps. A detached dataset no longer contributes
its map charge, and a fresh import does not restore cached maps.

### Show metadata-dependent worker dispatch

`fixed_reads_deferred_metadata` counts fixed buffered reads that the
owner dispatches to a worker because of the recent metadata hint.
It is a subset of `fixed_reads_deferred`. Reads that qualify by size
or a recent payload hit do not count, even when the metadata hint is
also present. A denied handoff does not count. The counter records
dispatch, not a successful reply or I/O completion.

Read this counter in the Pool activity and active dataset activity
rows of `pool status`. It follows the existing mounted read-cache
sample and lifetime rules: the Pool keeps retired mounts' activity
until export, and a fresh import starts at zero.

### Return forward credit if payload preparation fails

Prepare the selected forward prefix with a fallible allocation before
installing it. On failure, return its entire charge, including table
growth. Then run the ordinary one-page fallback. Keep the requested
bytes, admission limits, and forward counters on their existing paths.
This does not make the demanded-page allocator fallible.

Inject a failure after charging both table growth and multiple pages.
Check the exact charge of the fallback, the resident neighbor, and the
absence of extra pages. Use the mounted prefix and first-hit checks to
compare successful partial admission against the previous build.

### Show forward-fill activity

The Pool's mounted read-cache activity and each active dataset's activity
report `forward_fill_attempts` and `forward_fill_fallbacks`. Count one
attempt when a live fill ticket offers extra verified pages. Count a
fallback when the wider fill cannot proceed and the ordinary one-page
policy takes over, regardless of its result. A revoked ticket counts
as neither.

`forward_extra_offered_bytes` and `forward_extra_retained_bytes` count
only bytes after the requested page. Partial admission increases the
retained counter by the extra bytes installed. These counters accumulate
since import. They do not measure current residency or disk I/O.

`forward_extra_pages_first_hit` counts each extra page once per intact
forward fill, on the first owner-cache hit that overlaps the page. A hit
can touch more than one page. Reads served by the kernel without asking
the owner, and hits after a window joins another layout, do not count.
Compare this lower bound with extra bytes retained, not offered, to
estimate how much of the admitted data readers use through the owner.

### Show the buffered manifest charge

`mounted_read_cache.buffered_manifest_bytes` is the charge for the
Pool-owned buffered manifest slot. The owning dataset row reports the same
bytes; other rows report zero. `retained_bytes` already includes this
charge. The owner samples the slot and the data governor rows together.
The separately sampled mount payload still describes file bytes and tables,
not the decoded manifest.

### Show denied read refill growth

`mounted_read_cache.activity.refill_budget_denied_bytes` sums the extra
bytes the memory governor declined on ordinary mounted read-cache refills.
It includes table growth and subtracts the space the refill would free
from local replacement. The counter records each denial, even if a
sibling later funds the refill. It does not count scan bypasses,
standalone window extensions, or storage reads.

Read the Pool total as cumulative demand since import, not as the amount
of RAM needed to avoid future denials. Use dataset activity to locate live
requesters and `retired_activity` for contributions from detached mounts.

### Distinguish invalidation from cache pressure

`mounted_read_cache.activity.invalidated_bytes` sums the storage held by
entries counted in `invalidations`. This includes the occupancy bitmap
inside a packed entry, but excludes the mount's map and queue. A truncate,
live snapshot rollback, or close without cache retention can drop entries.
An in-place refresh and an invalidation with nothing resident add no bytes.

Compare it with `evicted_bytes` to distinguish invalidation from replacement
pressure. Both are cumulative counters since import, not storage I/O.
The Pool total already includes `retired_activity`: detaching a dataset
preserves its recorded invalidations without counting the cache teardown
as new activity. A fresh import starts at zero.

### Show refused files and windows before a first charge

At `tidefs/tidefs@a00ba7722` a dataset could have eight refused files
at the Pool limit and no row in `pool status`. Cumulative refusals
cannot distinguish eight retries of one file from eight distinct files.

Count each live bit or nonzero length as one file and each window as
one window, including a header at page zero. Count occupied groups and
capacity separately. Sample the four groups with the existing miss
history. Do not update counters on the read path. Only active mounts
contribute. A repeat can move a group without increasing its count.
After a sibling grant, remove the funded inode's hint and keep the
others, including windows. No hint reserves space.

Keep the governor's positive charges in `datasets`. For a mount with
history but no matching charge, report the dataset key and its history
under `uncharged_history` instead. Use the same sorted charge snapshot
for both lists. A concurrent refill can change the charge between the
history and governor samples. Never infer ownership of bytes from a
hint. A busy cache makes history unavailable, not empty. Check both
status formats before and after a grant and after reimport.

### Count refusal history losses under pressure

Four occupied groups can mean stable demand or repeated displacement.
At `tidefs/tidefs@7653dc1b8`, both cases showed the same occupancy.
Track `refusal_history_losses` in requester activity. Before inserting
a new group, remove any obsolete request for that inode. If four groups
remain, count each live member of the displaced group once. Use the same
member count as the status gauges. A range change alone, a grant, an
invalidation or a reset costs no losses. The counter saturates at the
mount and Pool like other read activity. Hits incur no new work.

Use the existing charge snapshot to show `mount_activity` beside
`mount_history` for a dataset with live hints and no retained payload.
Do not add a row just for past losses. The Pool keeps activity after a
mount retires. Verify the counts before and after the first grant, then
check a fresh import. Compare matching and distinct starting pages at
the same Pool limit. Neither the decision to grant space nor the byte
charges should depend on this counter.

### Group short read histories for nearby inodes

At `tidefs/tidefs@6a0e6bc89`, one file used a full summary even for a
single header miss. For a history with at most one body start, use the
space for the other starts as a 32-bit membership mask. Share a slot
only when the upper inode bits, generation, header kind, body start
and request size match. Keep the low five inode bits as an exact bit
index. Clear one bit on restore or invalidation. The last member frees
the slot. Histories with several body starts still use a slot per inode.

Search the same eight slots before spending a vacant slot. Require the
same 256 bytes per mount and no heap allocation or extra work on hits.
A group holds evidence, not file data. Test distinct bytes for the same
offset on 32 files, changed generations, empty bits and removal across
an inode group boundary. Check a single pass can't fill a window.

### Distinguish summary reuse from payload hits

At `tidefs/tidefs@938706da7`, the owner could recognize a returning
window from a short summary, but status didn't show whether the summary
helped or another file replaced it. Count `window_summary_repeats` only
on the miss that restores a summary and matches the range and generation.
A later match in the detailed history does not count again. Count
`window_summary_replacements` only when storing a departing history
requires overwriting an occupied slot. Taking the last member frees a
slot. Taking one member from a larger group can leave the table full,
so a repeat and a replacement can occur together.

Use the existing saturating activity totals for the Pool and its active
datasets. Neither event changes the cache hit count or payload charge.
Check the first twelve files, a thirteenth and the second pass. Keep
status work and extra locks off the read path.

### Recognize a return after four other files miss

At `tidefs/tidefs@b81bd0409`, reading the same window from each of five
files in rotation erased the evidence before the reader could return.
Keep four detailed histories. Save a summary of the departing history
in one of eight slots. Take the incoming summary before writing the
outgoing one. Try a matching group, then a vacant slot. If neither
exists, replace the slot indexed by the departing inode number modulo eight.
Check the full inode and generation before restoring earlier observations.
A collision can lose evidence but can't supply a match.

Save the header kind, request size and up to three interior starts.
Drop the wider scan bitmap and displaced offsets. A summary contains no
bytes, admission credit or eviction rights. Keep the existing size and
range checks. Forget both forms of evidence on invalidation, pressure
trim and dataset replacement. Limit the cost to 256 additional bytes per
mount, with no allocation or work on hits. Check five files that all
map to one slot and twelve consecutive files. Compare both builds and
OpenZFS on writable reopens. Require no fills on the first pass.

### Reuse a verified read window without claiming EOF

At `tidefs/tidefs@72910b120`, `dispatch_read` sent all 256 repeated
4 KiB probes of a 2 MiB file through the engine. A nonzero offset never
filled `ReadCache`. The whole-file cache could not help, and reading the
whole file for a single page would multiply the work on a cold miss.

Use the existing local buffered `noatime` path with a read-only handle,
writeback cache off and a whole-inode generation check. Under the existing
probe lock, remember the last eligible miss for each of the four most
recent distinct inodes. Match the inode, offset, length and generation.
A single mount-wide hint lost both files' evidence when readers alternated.
Four inline slots let the daemon recognize interleaved reuse without a
heap allocation or extra work on a hit. A fifth distinct miss moves the
oldest hint into a compact slot. A new length or generation replaces both
parts of this inode's hint. At the same length and generation, remember
whether the header missed and the last two distinct nonzero pages
when their ranges can share a slot. A signed difference can also identify
the preceding interior page.
Only a repeat can fill a window. Require a full reply, check the generation
again, and use the same charged table, queue and copy as a whole file.
Each inode can hold one entry. A first refusal leaves siblings untouched.
Direct I/O, block-volume reads and write-only kernel fills cannot seed it.

A window starts at its original offset. Check subtraction and require full
coverage before taking a slice. A window cannot prove EOF. Invalidation
and export discard its bytes and hint. No extra reads, persistent data,
background tasks or locks on streaming misses. A 64-bit offset enlarged each table
slot and caused two early refusals in the three-dataset refill check.
Instead, store a 32-bit index in 4 KiB units. Offsets that do
not round trip bypass retention. On 64-bit hosts the index fits beside
the reference flag without enlarging the slot. Competing misses can
replace the hint before a repeat. Three alternating nonzero pages can still miss on each request. Compare with the parent after dropping clean Linux pages
before each probe. Check exact
bytes across a boundary, a write, truncation, sparse extension and reopen.

At `tidefs/tidefs@e743f40ef`, alternating between a header and a later
page erased all demand evidence. If both ranges repeat and have equal
lengths, keep the two disjoint copies at one generation in one slot.
Store the header first and the other range second, with its original
page index. Check the file offsets before reading across the split. Neither
half proves EOF. A write invalidates
both. The queue and the donor walk treat the pair as one entry; status
counts two windows and charges both copies.

At `tidefs/tidefs@703118a2e`, two interior ranges could not share a
slot. Keep the higher page and a 16-bit distance to the lower page.
Zero distance denotes a header, so an existing header pair can still
span the whole representable file. For two nonzero offsets, require a
distance of 1 to 65,535 pages. Keep the earlier range first in memory
regardless of arrival order. Reject overlap and unrepresentable distances
before joining or remembering the second interior page. A request before
the lower page must miss just like a request across either edge.

At `tidefs/tidefs@44caabcbd`, even two adjacent windows missed when
a read crossed the split. If the lower window ends at the upper file
offset, both halves form one verified range at the same generation.
A covered read can use the joined slice without a second lookup or
allocation. Keep the two-window charge and record one hit. Otherwise
limit coverage to one half. Compare alternating 4 KiB and 8 KiB reads
on the same pair and verify gaps, partial coverage and stale generations.

At `tidefs/tidefs@d420c653b`, admitting a third range discarded both
halves, even when the reader still used one. For an equal-size window
at the same generation, keep the half that served the last nonempty
hit. Before the first hit, prefer the last range added. A miss cannot
change that preference. Require the new pair to pass the same distance
and coverage checks. Otherwise fall back to ordinary replacement.

Reuse the two paid halves, moving the retained bytes only if their
order changes. Record one window fill, leave the queue and chances
alone, and request no new credit. Test both crossing directions at the
byte limit. Compare a fixed anchor and a changing second range against
the previous owner. Verify exact bytes after a write and reimport.

Adding the second range needs fresh credit for its full length. Leave
the original range in place on refusal. Pairing alone cannot displace
another entry or take sibling credit. It costs a copy of the old range
when the pair forms, but no second table lookup on hits. Compare the
same alternating requests with the one-window owner and check the gap,
reimport, the byte limit and the old single-window cost.

At `tidefs/tidefs@b39bb9f39`, a cycle of three interior pages never
filled a window. The owner forgot the first page before it returned.
Keep a signed page difference in the hint's spare bytes. A match two
positions back can now establish demand. Do not retain scan data on a
first visit. A size or generation change still discards the hint.

For a repeated three-page cycle, store the three equal-size ranges in
file order. Encode both distances in the two bytes of the pair distance
field. Require disjoint interior ranges, each start at most 255 address
units from its neighbor. Require fresh credit for the third range. If
the distance, byte limit or governor prevents growth, keep the existing
pair turnover path. Only join consecutive byte ranges for a hit. Count
three windows, charge all their bytes and invalidate them together.
Compare the cost of packing the ranges once with repeated engine reads.

At `tidefs/tidefs@529540da9`, three live windows could mean one, two or
three eviction candidates. Count entries with one, two or three windows
in the existing status walk. Their weighted sum gives the window count.
Each entry contributes its payload length once, regardless of how many
windows it holds. Only attached mounts contribute to these counts. No
new work on reads, fills, eviction or invalidation.

At `tidefs/tidefs@b2cca9f09`, filling a new range could discard a
three-window entry even after hits on two of its windows. Use the layout
byte to remember the last two distinct starting windows of nonempty
hits. For a compatible fill, keep those two in file order. Move only the
bytes between the discarded slot and the insertion point. Give the new
range the lowest priority until a hit. Keep the payload allocation, Pool
charge, queue position and eviction chances. If length, generation or
gaps prevent reuse, fall back to ordinary replacement. Compare the same
two anchors as the third page moves before, between and after them.

At `tidefs/tidefs@bf277a763`, returning to a displaced third range could
fetch a 128 KiB chunk twice for the same 4 KiB page. Keep up to eight
previously displaced page numbers in each of the four existing demand
hints. This costs 128 fixed bytes per adapter. Only a successful change
to the three-window entry records a page. A scan cannot add pages to
this history. Remove an incoming page from the history on replacement.
Discard the history with the entry, hint, generation or length.

A returning offset still misses. Fetch and verify the bytes before
reusing them, with the same full-reply and generation checks as a
repeat. A history match does not supply bytes or count as a payload hit.
Measure repeated member reads, payload hits, retained credit and the
cost of the larger hint on the existing moving-range workload.

At `tidefs/tidefs@741e343d2`, a history match looked like any other
payload miss in Pool status. Count a miss that matches a displaced
window before the engine read. Count a displacement only after replacing
a distinct range in an existing triple. Those are subsets of misses and
window fills respectively. Either event can occur without the other.
Use two saturating counters in the existing per-mount stats. Merge live
and retired mounts at status time. No extra work on payload hits.

At `tidefs/tidefs@0c6242d27`, 283 of 293 misses in the moving-window
workload matched displaced pages. Keep up to eight 4 KiB interior pages
in one entry when displaced pages return within one aligned 256 KiB
region. Require fresh Pool and dataset credit for each page and for an
eight-byte presence bitmap on promotion. Charge that bitmap as index
space. The average hit must not allocate or copy a temporary page.

Use the population count below a set bit to find the start of the page
in the packed buffer. Stop coverage at the first missing bit. The bitmap
cannot prove EOF. On a refused expansion, replace only one paid page,
keeping the two most recent distinct starting pages. The eight-page cap
bounds a growth copy at 32 KiB plus index. No new table slot or queue
node. An incompatible request keeps the ordinary replacement path.

At `tidefs/tidefs@8e663887b`, cycling through four to eight cold pages
could miss forever. The owner remembered only the last three interior
misses until it had displaced a resident page. Track up to eight 4 KiB
starts in a single aligned 256 KiB region using one extra word per hint
(32 fixed bytes per adapter). Reset the sample on the ninth distinct
start, a region change or the first displacement. A repeated bit can
confirm demand for the page whose bytes the engine must still verify.
It cannot return bytes or count as a hit on displacement history.

Use the existing generation, inode and length fences, full-reply rule,
and Pool and dataset credit checks for each fill. Keep the two- and
three-range paths for wider spacing. Compare cold loops after two passes,
check the first pass retains nothing and verify a single scan across
several regions. No bitmap work on payload hits.

At `tidefs/tidefs@2605ae933`, an unlink with live handles skipped
invalidation, but release had no record of the missing link. The last
close could leave cached bytes charged to the Pool and accept a stale
fill. Track the missing link alongside the open count. Use the same
rule when rename replaces a target. A temporary file starts without a
name. Adding a link cancels the pending invalidation.

If no handle remains, invalidate on last-link removal as before. Otherwise
preserve the generation through all but the last registered close. A
stale handle cannot use up a reference. After the last close, advance
the inode generation and drop the read copy even if release reports an
error. Preserve the error and do not discard dirty pages on error.
This adds no lookup to reads or extra map to ordinary opens. `CachedWholeFileRead`
models one inode, assuming serialized handle and link updates and an
available next generation. Check the generation in the adapter and the
retained bytes through `pool status` on a writable mount.

At `tidefs/tidefs@8a4540203` each generation check tested up to 1,024
writes to the inode, including on cache hits. The owner appends range
invalidations under the generation lock. Generations increase or stay
at the counter limit. Search backward and stop at the first overlap.
Take the greater of that generation and the inode or dataset floor.
Keep the empty-range rule and both half-open endpoint comparisons.

A buffered local read checks the whole inode, including sparse extensions
outside the requested range. It usually needs just the last record. A
narrow read can still visit all records if none overlap. Changing search
order must preserve the result for both cache probes and fill checks.
`CachedWholeFileRead.newest_overlap_matches_scan` models each record
by its generation and the result of the overlap test. Compare with a
full scan across resets, counter saturation and the range limit. Measure
warm probe time and application time separately on a writable mount.

At `tidefs/tidefs@a1238d24d`, `HIST_READ` measured all reads together.
Split cumulative dispatch time through the cache decision between hits
and misses. Include handle checks, generation fences, lock wait and
copying a hit or recording demand on a miss. Exclude the engine read,
atime work and FUSE transport. Bypasses have no sample. Preserve the
existing handler histogram and its boundaries.

Reuse its start time. Read the monotonic clock once more under the
existing cache lock and add to one of two saturating 64-bit counters.
Use the same mount lifetime and Pool merge as the corresponding counts.
Compare the paired warm-read control and check times against serial
application reads with no other workload on the Pool.

At `tidefs/tidefs@8df851a8e`, a hit without access-time work read the
clock for dispatch start, cache completion and handler return. The last
two samples covered the same read. Use the cache completion sample for
both counters on that path. Record the handler histogram after releasing
the cache lock. If the owner still has work to do, keep the timer through
the access-time update or engine read. Count a failed dispatch once too.

At `tidefs/tidefs@d70b2e4ba`, the owner reported payload activity only
for the Pool. To tell which dataset benefited, group the same mount
samples by their governor partition at status time. Match each charge by
its full key, never by row order. Use the same saturating addition as the
Pool. The temporary map has at most one entry per distinct mounted
dataset. Reads and unmounts need no new allocation or lock.

Only the Pool total includes detached mounts. A remount starts fresh.
If sampling fails, withhold all activity. A charge without a matching
sample has unknown activity. Compare the quiet child and busy root before
and after a hit, child detach and remount. Reject the change if the
child's hit appears under the root or disappears from the Pool total.

At `tidefs/tidefs@08c1c8f26`, the ninth distinct 4 KiB miss reset a
64-bit sample. Even when a Pool had room, a reader looping through an
aligned 256 KiB region could keep fetching every page from the engine.
Use all the positions in the existing word. Record only interior page
starts from the same region and generation. Preserve the separate header
rule. Changing regions starts a new sample. An isolated scan still buys
no payload.

Keep the sorted, packed entry. The owner needs a repeated miss, fresh
verified bytes and both Pool and dataset credit for each extra page.
Don't preallocate the whole region on a sparse repeat. The tradeoff is
copying during growth: at most 63 old pages on one fill and under 8 MiB
of old payload over a full expansion. Hits still use the same bitmap
rank. A full region holds 256 KiB plus eight bytes and leaves as one
entry. This can tie up more credit behind a single frequently used page.

Compare both passes and subsequent reads on the same mounted file with
unchanged TideFS and OpenZFS. Check exact replies, a scan of other
regions, overwrite and reimport. Reject the change if the scan displaces
the loop, the owner exceeds its credit or growth costs more than the
engine work saved on repeated reads. This addresses misses, not the
transport cost of an owner hit.

At `tidefs/tidefs@b83d61f4f`, a reader crossing a multiple of 256 KiB
could lose the whole sample despite visiting just 64 adjacent pages.
Let the 64-bit word follow demand. Move the base by the smallest distance
that includes the incoming page. Drop demand outside the new interval.
For a resident entry, refuse a shift that would lose a page. Translate
both preferred slots with the bitmap before growing or replacing a page.
Packed bytes stay in file order. Do not change the stored base until the
fill succeeds. Wider sets retain the existing fallback to replacement.

The base costs one extra 32-bit field in each demand hint (32 bytes per
adapter including padding). A packed entry already stores a base. No
extra allocation or lock on hits. Compare pages 96 through 159 with the
aligned loop on mounted TideFS and OpenZFS. Check gaps, scan resistance,
maximum offsets, pressure and reimport. Reject if a shifted bit aliases a
different page, a one-pass scan earns storage, or crossing the boundary
still loses the loop. The working set must fit in a 64-page span.

At `tidefs/tidefs@e63a5904e`, two page hits could protect 256 KiB
against a new file and cost another file its entire entry. At the local
byte limit, check the head of the clock before looking for a victim. If
it holds a referenced cluster, keep its two preferred page starts as a
pair with the same generation. Spend one chance and move it to the back.
This heuristic can lose other pages from a wider working set. Limit the
trade to cases where the released charge covers the new file and table
growth, but does not exceed twice the new payload. A shortage of entry
slots still needs an eviction. Leave replacements of the same inode and
cross-dataset admission alone.

The owner copies two 4 KiB pages once on this pressure path. Verify the
slots and obtain the new buffer before changing the old entry. Keep the
credit until the new fill commits, then release the difference. Count a
trim and the gross charge it freed, including the bitmap, separately
from evictions. Test the same mounted workload before and after the
change. Check both retained pages, a discarded page, the first whole
file, the incoming file and exact charges. Reject a trim that loses a
preferred page or needs fresh Pool credit.

At `tidefs/tidefs@740f3fe61` a refused window could miss for as long
as a sibling held cold payloads. At `tidefs/tidefs@5cfbe8435`, alternating
refusals for two files erased each other's demand. At
`tidefs/tidefs@08bc3137b`, a rotation of five whole files displaced each
refusal before it could repeat. Keep four inline groups per mount,
most recently used first.
Whole files with the same generation and length share a bitmap over
one aligned block of 32 inode numbers.

At `tidefs/tidefs@21f98d97c`, a refused window occupied a group by
itself. Five such windows could evict each other before the first retry.
Group windows with the same generation, first page and exact length
using the same 32-inode alignment. Keep separate bitmaps for whole
files and windows, even at page zero. Store the page, length and bits
in three 32-bit words. FUSE only offers a window for a full reply to a
32-bit request. If a length cannot fit, forget the old hint for that
inode without recording a narrower length. Keep whole-file lengths at
full width. Count live window bits, not groups, in `refused_windows`.

Compare eight matching windows on separate files at the Pool limit.
The first partial reads and first refusals must leave both donors intact.
Check the exact bytes, per-file grants and donor losses, then unmount a
donor and reimport. Test page, length, generation and block mismatches
and removal of one member without disturbing the rest.

At `tidefs/tidefs@03254180f`, eight windows on pages 23 through 30
lost 196 of 200 requests at the Pool limit. One common page per bitmap
forced eight groups into four slots. For equal lengths and generations,
let a singleton bitmap convert to the same eleven-inode page layout as
the miss summaries. Use one byte per inode for a first page from 1 to
255. Zero marks an empty cell. Keep a header, a larger page or an
already shared bitmap in its original form. The eleven cells and the
32-bit length fit alongside the range tag in the existing slot.

Decode the cell to the original page before comparing the full refusal.
Removing a file clears only its cell. Count nonzero cells for both
occupancy and losses. Check that the eight requests can now repeat
without losses, that matching pages retain the 32-inode bitmap and
that changing the page, generation or length cannot fund a different
request. The history still has four groups. With four unrelated ranges
or distant files a fifth group can still displace the oldest one.

At `tidefs/tidefs@c2c48a34b`, five different lengths could displace all
four groups on each pass. Give a singleton bitmap a second layout for
mixed lengths. Store one byte per inode in an aligned block of 15, with
zero for an absent file and 1–255 for its exact length in 512-byte units.
Convert only if both files share that block and generation and both
lengths fit without rounding. Keep a bitmap with multiple members intact.
Use the original full length for a file that cannot share a size table.
Never treat a neighboring file's length as proof of this file's demand.

Only an exact repeat can ask a sibling for credit. Before adding a new
range or generation for the same inode, remove its old membership. An
invalidation clears that file alone. Drop empty groups and evict the
least recently used group only when a new one needs its slot. A hit on
a group can keep other members longer, but never qualifies them without
their own refusal. Keep the 128-byte history on the 64-bit owner. Don't
allocate, reserve credit or consult the history on a payload hit.

At `tidefs/tidefs@6cc368db8`, each successful fill cleared every hint.
Eight neighboring whole files needed 36 deferrals and nine passes to
warm up. Keeping the rest of the funded group fixed the single-group
case. At `tidefs/tidefs@3ee7a5235`, two windows still took three
refusals because the first grant forgot the other file.

When a sibling funds a repeated read, remove only that inode from the
four groups. The exact repeat promoted its group to the front. Drop the
group when its last member leaves. Keep the order of the others. A
local fill or a cache reset clears all groups. Failed transfers consume
no hint. The owner can now transfer space sooner on a second pass over
several groups, but must price each fill and check its donor again.

Alternate distinct windows at the Pool limit. Neither the first partial
reads nor the first refusals may evict a sibling. Check that the next
pass funds the windows with the same total donor loss and credit as
before. Changing the range or generation still requires a new refusal.

Compare eight files from one group at the Pool limit. The first pass
must not move any charge. On the second pass, check for the same total
credit and donor losses as the nine-pass warmup. Also rotate eight
different lengths and check the exact byte counts through unmount.
Check distinct ranges, group boundaries, invalidation and a partial-read
rotation as controls.

For a window, skip cold victims larger than twice the
net growth, including table charges and local replacement credit. The
owner still tries at most four sibling mounts and eight entries per
mount. The requesting dataset does not count toward the four probes.
One governor turn checks the cold candidates from a donor in probe order.
Skip a candidate if losing the whole entry would leave that donor smaller
than the recipient after the refill. Move credit for the first candidate
that satisfies both budgets. A busy donor, a scan or a failed exchange
leaves resident copies intact.
No capacity is reserved between misses.

A cache entry holding one full 4 KiB page can use the same sibling
exchange to add a disjoint page from the same inode and generation.
A first admission refusal leaves the resident page alone. On an exact
repeat, allocate the pair before transferring credit. Allow one cold
copy of at most 8 KiB to fund the 4 KiB growth. The existing per-dataset
limit, donor floor, and scan bounds still apply. The EOF tail, wider
windows, and packed clusters keep their existing local-only rules.

A header starts on page zero, just like a complete file. Keep the copy type
separate from the index. The existing offset-zero size check
distinguishes the cases. A reply covering the entire file keeps its
usual first-read admission and can prove EOF. A smaller reply must cover
the entire request and match a repeated miss. If the size check fails,
retain neither. No new size lookup or additional payload copy is needed.

### Balance recent and frequent inodes by record weight

At `tidefs/tidefs@3a4223e57`, a strict mounted `stat` scan left 82
records in the frequent lane (T2) and just one in the recent lane (T1).
Several probes can serve one syscall. After the governor refuses growth,
the last probe can install a record in T1 that the next lookup evicts.
Revisiting its eviction history (B1) moves the target by one byte, and
both replacement paths compare that target with *all* resident weight.

Adapt the T1 target from Megiddo and Modha's ARC (FAST 2003).
TideFS charges variable-sized records. Move the target by the evicted
record's weight, up for B1 and down for B2, within the dataset's record
limit. Do not amplify a single signal by a ratio of history sizes: the
governor can deny history storage independently. When T1 is at or below
its target, prefer a suitable victim from T2. Probes still return a miss
for either history hit.

A fast `stat` can probe a missing inode just once. On a scan of eight
recent names, seven probes found B1 entries and none could refill: each
new inode replaced the previous refusal hint. Let a B1 or B2 hit set
the same one-inode hint. A repeated lookup can then reuse one funded
slot even if the kernel issues no second probe. Invalidation removes
the hint. An eviction record cannot supply inode data or RAM credit.

Track one T1 byte total per ARC. Count only inserts, promotions and
removals, not T2 recency updates. Subtract planned T1 victims before
choosing the next lane. Neither history nor the target pays for admission.
Keep the existing protected-record, table and governor checks, including
the bounded search on a denied fill. No new lock, background scan, disk
state or recovery work. The risk is displacing useful T2 records as T1
grows. Compare another pass over a scan tail and a reused frequent record
on the same strict mount, then check exact values after reimport. A scan
with no reuse should not grow the target. This checks local reuse, not
release performance, multiple clients or parity with another filesystem.

## Future Kernel Page-Cache Targets

| Milestone | Cache Layer | Target role |
|---|---|---|
| kmod-posix-vfs baseline | Kernel page cache | Primary byte-residency plane for FUSE and kmod mounts |
| VFS writeback expansion | Kernel dirty-folio tracking | Authoritative dirty tracking; replaces userspace DirtySet |
| Block kmod | Kernel block I/O page cache | Block-device page cache for ublk direct and ext4 mounts |
| Full-kernel no-daemon | Kernel page cache (unified) | Single authoritative cache plane; all userspace caches disabled |

## Validation And Claim Boundary

This document provides the cache/page-cache authority vocabulary used by
current source comments. It records the local whole-file cache removal and
keeps local-fs `page_cache/` and the FUSE daemon `ReadCache` classified as
derived rather than durability authority.

It does not close the writeback-cache correctness gate, performance evidence,
mmap durability, full-kernel no-daemon integration, production readiness, or
successor/comparator claims.

| Evidence class | Boundary |
|---|---|
| `cargo test -p tidefs-cache-core` | Exercises page cache, weighted ARC, L2ARC, and path lookup cache; non-closing by itself. |
| `cargo test -p tidefs-local-filesystem` | Exercises inode cache, local page cache, dirty page tracker, writeback, and content-read units; non-closing by itself. |
| Kbuild / kmod-posix-vfs cache integration | Deferred to kernel work; not established by this document. |
| Full-kernel no-daemon | Deferred to the full-kernel milestone; not established by this document. |

## Related Documents

- `docs/PAGE_CACHE_WRITEBACK_AUTHORITY.md` and
  `docs/PAGE_CACHE_INVALIDATION_AUTHORITY.md` -- current
  page-cache/writeback/mmap and invalidation authority
- `docs/REVIEW_TODO_REGISTER.md` -- current review debt and unresolved TFR-008 cache/writeback/recovery boundary
