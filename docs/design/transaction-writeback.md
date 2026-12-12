# Transaction writeback, dataset intent logs, and shared memory

**Status: implementation design and contributor handoff.** The
[Pool writeback design](pool-writeback-and-reuse.md) owns the common
commit and reuse contract. Start its foreground implementation with a
bounded Pool-owned buffer for whole in-flight transactions. Give each
dataset a durable intent log in reserved member space outside normal
transactional allocation. Use it for `fsync`, synchronous writes, and all
synchronous metadata operations. Throttle admission, retain hot data and
metadata in shared host memory, and use the same transaction protocol for
buffered and direct I/O. None of this changes a runtime path yet.

The [raw replay control](../../validation/performance/hosted-singleton/RAW-HEADER-LAST.md)
remains a constraint: speculative worker writes must stay out of any
range ordinary replay or relocation can consume. Reserving intent-log
space does not make it an arena for general writeback.

## Common layers and existing code

| Layer | Responsibility and starting point |
| --- | --- |
| Carrier | FUSE, ublk, and other carriers own request authorization, caller buffer custody, cancellation, and replies. They pass exact data or mutation effects and a durability requirement to the dataset engine. They do not allocate member offsets or schedule per-mount workers. |
| Dataset engine | Owns file or volume semantics, the dirty read overlay, dependency capture, and operation encoding and replay. Reuse filesystem [dirty range coalescing](../../crates/tidefs-local-filesystem/src/write_buffer.rs), [admission](../../crates/tidefs-local-filesystem/src/admission.rs), and applicable [intent operations](../../crates/tidefs-local-filesystem/src/intent_log.rs). |
| Pool Runtime | Owns the transaction buffer, admission, conflict order, the durable reply decision, and ordered publication and recovery. The [commit group model](../../crates/tidefs-local-filesystem/src/commit_group.rs) is a starting point. The current [filesystem sync path](../../crates/tidefs-local-filesystem/src/lib.rs) can still make an incoming write drive a commit. |
| Pool Store and log carrier | Own member geometry, exact placement, framing, barriers, and readback. The existing dataset-scoped intent keys are not a physical reservation. Extend the existing log contract; do not add another root selector or replay authority. |
| Host services | Provide bounded, separate read and write lanes shared across Pool processes, plus separate maintenance lanes and shared primitive compute. The memory service provides leases and budgets, not logical authority. Build on the [cache governor](../../crates/tidefs-cache-core/src/governor.rs), [residency policy](../../crates/tidefs-cache-core/src/weighted_arc.rs), and existing [host admission](../../crates/tidefs-cache-core/src/mounted_ram.rs). Host admission alone does not share payload pages. |

Put each check at the layer that owns its invariant. Pass typed buffer
leases, exact ranges, versions, and completion evidence rather than
copying the payload or exposing another layer's mutable state. A shortcut
must name the boundary it crosses, preserve the checks and lifetime, and
show a measured gain over the layered path on a real carrier. Document
that exception beside its caller.

## Hold whole transactions in flight

Start with one open and one sealed group per Pool under a shared budget.
Before changing the live view, reserve memory, work slots, exact log
credit when required, and enough member space to reach final selection.
A short buffered write tracks the accepted prefix. A clean refusal must
leave earlier accepted work intact.

Seal each group with immutable data leases, expected object and namespace
versions, its dependency cut, and its credits. The owner can admit a
successor while workers prepare the sealed group. Independent jobs can
finish out of order. Only the owner can revalidate conflicts and publish,
and it must preserve dependency order. A conflict can suppress a reply
without releasing a worker's physical custody. Drop a failed transaction
only if no included successor or durable intent depends on it. An
uncertain durable result fences the affected authority until recovery.

Keep the dirty overlay readable across open and sealed groups. A truncate,
punch, overwrite, or client exit cannot release a worker's pages or
member range before a terminal result. Retain acknowledged but
uncheckpointed intents and their dependencies until the selected root
covers them. Intent durability does not by itself release dirty credit
or satisfy a final-placement barrier.

## Reserve a persistent intent log per dataset

Put log extents in protected member geometry, outside ordinary append,
allocation, relocation, and retirement. Each dataset owns a bounded
extent set, durable sequence and reuse boundary even on a physically
shared log device. Bind those to immutable Pool and dataset identities
and an incarnation. Rename preserves identity. Destroy or reuse requires
terminal custody and durable retirement. An older reader that cannot
honor the reservation must refuse the layout. Start with a raw singleton
on disposable media. Mirrors, parity, and a dedicated log device need
equivalent roster and failure evidence before adoption.

1. Capture the exact operation and all dependencies needed to replay it.
   Store data inline or reference exact durable, protected operand
   births. A pointer to a dirty buffer is insufficient.
2. Write an immutable record with dataset and owner incarnation,
   sequence, selected-base identity, expected versions, exact length,
   and integrity. Persist referenced operands before publishing the
   log boundary. Verify both the record and durable boundary under the
   requested roster policy before replying.
3. On import, verify the selected dataset root and durable log prefix.
   Replay only complete uncovered records in dependency order. Ignore
   a prepared tail. A damaged record that the durable head covers is
   an error, not permission to skip an acknowledged operation. Replay
   must be idempotent and reject wrong identities or missing operands.
4. Commit through the existing Pool publisher. The selected root records
   which prefix it covers. Recycle a slot only after root coverage,
   durable log retirement, and terminal custody. If the log fills,
   schedule drain and throttle. Reserve head and retirement progress
   separately so a full log does not have to allocate from the waiting
   transaction or overwrite a live record.

### Cover synchronous metadata

Audit the installed callback policies for file and directory `fsync`,
`fdatasync`, `O_SYNC`/`O_DSYNC`, synchronous writes, and each metadata
syscall with synchronous completion. Cover create, mkdir, link, unlink,
rmdir, rename, truncate, hole punch, mode, owner, timestamps, xattrs,
ACLs, and flags where the policy makes them synchronous. `fdatasync`
must cover the metadata needed to retrieve the bytes. A dirty `FLUSH`
still reports its required close errors; it is not a substitute for
`fsync`. A clean sync can reuse exact evidence for an already durable cut.

A rename involving two directories in one dataset is one replay unit.
Record both parents and all replacement and link-count effects. Keep
existing cross-dataset rules and do not split an operation that needs
atomicity across logs. Explicit final-layout requests still require
selected placement. A log record alone does not satisfy those requests.

## Throttle writes before accepting more dirty state

Use one admission ledger for Pool transactions under the host budget.
Account for physical bytes through selection, dirty bytes and metadata,
worker and completion slots, pinned cache, log occupancy, and pending
publication and retirement. Charge pages once despite aliases. Count
additional live generations and required transform scratch separately.
Keep limits at host, Pool, and dataset scope. Hold a progress reserve for
log seal, checkpoint, and retirement. Do not spend the recovery floor.

At the low watermark, schedule drain. At the high watermark or on
exhausted credit, park requests before accepting bytes or return the
carrier's established retry/error result. Wait outside dispatcher and
owner critical sections. Resume on actual credit release. Use bounded
fair waiters, an age limit for sealing, and a finite sync cut so a hot
writer cannot indefinitely delay an earlier barrier. Cache pressure can
evict clean pages, but cannot evict dirty data or release a worker's
lease. A blocked or failed member must not make accepted work or waiter
memory grow without bound.

## Share memory without weakening direct I/O

Use a host-wide allocator for cache pages and in-flight payload storage
across Pool processes. Keep cache admission and authoritative lookup in
the live Pool owner. Retain verified extent data, decoded metadata,
inodes, directory/index pages, and receipts up to the available budget.
Reclaim cold clean pages first. Let active Pools borrow idle clean
capacity subject to host limits. Do not cache speculative data as clean,
or let a second cache own dirty data or publication state.

A cross-process handle identifies a bounded range, allocation generation,
Pool and dataset identity, and access rights. Owners lend only authorized
pages and subranges. Map published pages read-only to consumers; grant
exclusive writable custody to a producer only while filling an unpublished
buffer. Validate the completion before promotion. Old handles cannot
access a reused page. Reclaim after provider death only after custody is
known terminal. Prevent unrelated Pools from mapping plaintext or stale
contents; do not rely on secret slot numbers. Never treat a shared memory
mapping as persistence.

`O_DIRECT` bypasses the kernel page cache where the carrier promises it;
it is not a durability mode or an alternate transaction path. Use the
same dependency order and overlap checks for buffered I/O, direct I/O,
and mapped writeback. A direct read of dirty data must use the exact
live view or wait for the conflicting transaction as required. A direct
write must order against overlapping dirty bytes and update or invalidate
conflicting cache generations before exposing its new view. Preserve the
carrier's alignment and partial-I/O rules, and the stronger obligations
of `O_SYNC`, `O_DSYNC`, FLUSH, and FUA where applicable.

Pin or transfer an aligned caller or carrier buffer if its ownership and
lifetime allow. Reuse the same lease through verification, writeback, and
cache promotion where the representation permits. Do not add a full
payload copy just to cross a layer, coalesce a request, or warm the cache.
Count unavoidable boundary copies, transform output, and alignment
fallbacks separately. No zero-copy claim without measuring the actual
carrier, including mixed buffered and direct access.

## Implementation pieces contributors can take

Claim one row in the [backlog](../PRODUCT_BACKLOG.md) before touching code.
The rows share the contracts above; each can validate its own interface
without creating another runtime path or authority.

| Piece | First real acceptance test |
| --- | --- |
| Pool transaction buffer and publisher | Two ordinary writes on one mount enter independent work while the first is held. Replies and a captured barrier obey dependencies. Cut before and after selection and check exact acknowledged bytes and guards. |
| Dataset log geometry, seal, and recovery | Two datasets on one disposable Pool use disjoint finite reservations. Cut before the durable log head, after head before root, and after root before slot reuse. Verify exact replay, no duplicate apply, wrong-dataset refusal, full-log progress, and no older-reader allocation into the reservation. |
| Synchronous metadata and data integration | Inventory real carriers and policy flags. Start with file `fsync` and one synchronous namespace operation. Kill the owner after success and before root selection; verify exact data or namespace, both rename parents, link counts and unaffected guard. Extend by operation family. |
| Throttle and scheduling | Drive above device service rate with multiple datasets and one slow member. Check plateau in resident, pending and uncheckpointed bytes, bounded waiter depth, independent reads, finite sync progress, and clean release after recovery. |
| Shared memory and cache | Two Pool processes contend for one host byte budget. Show actual shared pages, owner-side hot retention, reduced member reads, and no reader or writer reusing a held page after failure. Measure kernel and userspace copy counts and resident bytes separately. |
| Direct I/O and coherence | Use real aligned direct and buffered handles against the same ranges. Race reads, writes, mmap writeback, truncate and invalidation. Verify exact bytes and errno at each declared cut and cold reopen; count copies and compare with the current direct path. |

Use a checked model for the changed state transition and test the actual
Linux carrier. Compare real mounted work against matched OpenZFS through
the same recoverable cut and through final placement, including deferred
drain and retirement. Report throughput, tail latency, memory and log
occupancy, stalls and payload copies. A process kill is not a power cut.
Keep unqualified candidates off `master` and use disposable pools only.
