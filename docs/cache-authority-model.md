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
| **L2ARC** | `tidefs-cache-core` | Persistent second-level read cache on fast NVMe/SSD devices | None -- every entry has an authoritative copy on main pool devices | **Derived** | Kernel page cache is the final L1; L2ARC is a userspace flash tier |
| **InodeCache** | `tidefs-local-filesystem` | ARC of derived inode and directory records; ordinary mounts share an 8 MiB resident weight limit per Pool owner and 4 MiB per dataset | None (metadata-only) | **Derived** | Future kernel inode cache |
| **local-fs PageCache** | `tidefs-local-filesystem/src/page_cache/` | Page cache mirroring object-store content with its own DirtyPageTracker and reclaim | Derived from object store; never authoritative for durability | **Derived** (delegates to cache-core PageCache for page-level authority) | Merged into kernel page cache in kernel mode |
| **DirtyPageTracker (range)** | `tidefs-local-filesystem/src/dirty_page_tracker.rs` | Per-inode dirty range tracking with coalescing for writeback flush path | Authoritative for dirty byte ranges awaiting flush | **Authoritative** | Replaced by kernel dirty-folio tracking in kernel mode |
| **DirtySet** | `tidefs-local-filesystem/src/writeback.rs` | Writeback dirty accounting: data bytes, metadata ops, dirty inodes, catalog dirty flag | Authoritative for dirty-state classification and commit-group triggers | **Authoritative** | Replaced by kernel writeback in kernel mode |
| **FUSE ReadCache** | `tidefs-posix-filesystem-adapter-daemon` | Whole-file copies keyed by inode within each mount. Ordinary mounts share a 32 MiB retained-payload limit per live Pool owner, with 16 MiB per dataset. | None (non-authoritative by design) | **Derived** (not dispatched through cache-core PageCache) | Not applicable in kernel mode |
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

   A whole-file fill uses the existing generation check and charges the
   mounted dataset before making a retained copy. If the Pool is full, the
   miss returns the authoritative read normally without retaining it. One
   dataset cannot evict another dataset's bytes. `tidefsctl pool status`
   reports the reservations and their charges by dataset. The inode ARC and
   whole-file payload cache share one 40 MiB Pool governor, but neither can
   spend the other's reservation. An inode lookup or directory reply does not
   require retention. ARC charges use record weights; they are not an RSS
   measurement and exclude ARC bookkeeping, the live namespace, transient
   replies, the kernel page cache, and dirty bytes.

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
