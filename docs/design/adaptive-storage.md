# Adapt storage work to the data, machine, and failure domains

**Implementation design, not a support statement.** A Raspberry Pi can hold
a large sparse volume. A large server can host a million mostly empty
directories. A filesystem spread across sites can have a single hot file.
Picking a “small” or “cluster” engine at install time gets all three wrong.
Use the [same ownership boundaries](../ARCHITECTURE.md#shared-code-and-dataset-policy)
and change the cost of each operation where that cost arises. The
[contributor tasks](../PRODUCT_BACKLOG.md#shared-storage-implementation) use
the existing delivery order and performance gate.

## What the system may change

The operator chooses [dataset protection](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md).
The engines define logical effects, ordering, and the recoverable result.
Adapt the representation of a region, the execution of a request, and the
amount of parallel work. Never adapt the required failure set, consistency,
permission checks, checksums, encryption requirement, logical block size,
or sync semantics to meet a latency target. A slow site can make an agreed
write unavailable. It cannot turn that write into an asynchronous copy.

There are three different reasons to switch:

1. **Fit.** The next edit outgrows an inline record, fills a page, creates
   a hole the current form cannot encode, or exceeds a bounded work limit.
   Split, promote, or choose another legal form as part of the edit. Reserve
   the worst permitted change before accepting bytes. If no form fits,
   refuse the edit before it can strand an earlier accepted write. Never
   wait for a workload sample to make a necessary split.
2. **Cost.** Both forms fit. Prefer a deterministic local decision during
   an already necessary rewrite when it removes work without adding any.
   Otherwise require a measured advantage over keeping the current form.
   A cold object needs no counters and no background conversion. Choose a
   simple initial form. On shrink, merge only below a lower occupancy bound
   that leaves room for growth. Splitting and merging at the same boundary
   can rewrite a tree for every insert/delete pair.
3. **Ownership.** Changing the allocator, publication group or writer moves
   authority. It requires an explicit fenced handoff with a durable cut.
   Queue depth, a hot key, a bad link or a timer can propose it, never
   authorize it. Local-to-cluster conversion still needs the explicit
   [mode change](../adr/0007-local-and-clustered-posix-block-modes.md).

Share byte accounting, verified page references, conflict and lifetime
rules, and the admission decision. Do not introduce a universal collection,
policy interpreter on each lookup, or a worker and feedback loop per object.
Use a compact representation directly until there is a second real case.

## Where to switch

These are choices for implementation. Links identify the code to change
or compare against, not proof that the choices already ship.

### Metadata and logical ranges

Trace [one rename through publication](bounded-metadata-publication.md) before
choosing a faster index. Count the manifest work and Pool checks as well as
the paths edited within the directory.

| Unit | Compact or quiet case | Trigger and larger or hotter case | Bound to keep |
| --- | --- | --- | --- |
| [Catalog and typed roots](../../crates/tidefs-pool-runtime/src/pool_root_wire.rs) | Sorted inline entries for a small catalog. | When the next serialized edit exceeds the root budget, use authenticated copy-on-write pages by stable ID and a separate ordered name index. Keep subtree counts and protection summaries. | A rename changes name paths and affected links, not every descendant ID. Select name, ID, root, and accounting edits together. No full catalog clone or re-encode per data write. |
| [Directory](../../crates/tidefs-local-filesystem/src/directory_table.rs) | Use the existing sorted inline rows and counted leaves. | Split by encoded bytes. Grow fanout within a bounded page when depth costs reads. For repeated lookups add a disposable prefix or hash index only on hot leaves. For scans walk ordered leaves, not the hash table. | Full name comparison resolves collisions. Preserve ordering, cookies, hard links and atomic cross-directory rename. A one-name lookup follows one verified path, not a manifest scan. |
| [Inode attributes](../../crates/tidefs-local-filesystem/src/xattr_dispatch.rs) and small values | Pack short sorted keys and values into the inode budget. | Spill large values by reference, then split the key index if it no longer fits. Repack only when the complete next record fits the lower bound. | One large value must not force reading unrelated values. Retain ACL checks, empty vs absent, exact list sizes and atomic replace semantics. |
| [File content](../../crates/tidefs-local-filesystem/src/content.rs) and [volume ranges](../../crates/tidefs-pool-runtime/src/volume_map_wire.rs) | Inline small file bytes. Represent an empty range without allocating payload. Coalesce consecutive compatible mappings into runs. | Index fragmented regions by logical offset. Use sorted spans for long runs, bitmap and packed references for dense independent blocks, and sparse radix branches for distant ranges. Split hot overwrite regions from adjacent long sequential runs. | Cost follows changed paths and returned bytes, not EOF, virtual capacity or number of historical edits. Preserve holes, unwritten allocations, dirty overlays and exact object offsets. |
| [Transaction manifest](../../crates/tidefs-local-filesystem/src/persistence/manifest_pages.rs), snapshots and clones | Inline short manifests. Share immutable subtrees and pin their roots. | Keep bounded leaf splits and page identity. Index page references when the directory itself grows. Walk differing subtrees for incremental send and deletion. | An unchanged page needs no rewrite. Authenticate parent ranges and omissions. Bound deletion by a resumable cursor, including the last reference. |

Share a range editor only below the distinction between file EOF and volume
capacity. It takes an ordered logical interval and immutable references,
splits overlaps, preserves untouched slices, and returns changed references
and retirements. The caller supplies file-tail and block-discard semantics.
A reference includes its object offset and validity range. Merging adjacent
logical ranges cannot merge different births or invent contiguous physical
bytes. Compare the installed paths above before reusing a standalone
[polymorphic map](../../crates/tidefs-extent-map/src/polymorphic.rs). An enum
or promotion threshold in another crate does not change those paths.

### Retain the first compact file body on sparse growth

The default local Linux FUSE path at `tidefs/tidefs@b119c3df` closes
an initially dense file by materializing its dirty bytes through
`flush_open_handle` and `materialize_write_buffer`. Even one non-hole
chunk normally publishes a chunk and its versioned manifest through
`publish_sparse_patch_batch`, with placement evidence for both. Reading
it follows the versioned content key, then the chunk key, using
`MountedContentReadAuthority`. The full Linux 7.0 archive at
`tidefs/tidefs@79d19afa` took 523.15 s to extract and 87.26 s for explicit
syncs. Stock timing measures the whole path, not an attribution to these
objects. A separate 16,384-file census found 11,163 dense-layout
candidates. This does not predict a time saving or remove the serial
close barrier.

Use a single versioned body for a newly written, complete, short dense
file. That object is both the starting layout and immutable payload.
When an edit extends it into a later chunk without touching the prefix,
reference that exact predecessor body from the successor sparse layout
instead of copying it. The row carries the old version, checked stored
length, visible prefix length, digest and placement generation. The
filesystem verifier binds it to the same dataset and inode. The Pool
still verifies the actual object through the ordinary selected placement
and exact receipt reads. The range after its visible bytes is a hole,
not extra bytes supplied by the old object. An overwrite touching the
prefix can use ordinary chunk publication. A shrink may shorten the
visible interval but a later growth cannot widen that old reference.

Do not enable the legacy inline writer: its sparse conversion reads and
rewrites the old prefix, and it lacks mounted replicated repair
reconciliation. Do not have the same object appear to have two keys or
reuse an old receipt under a new birth. Keep the existing chunked layout
for old files, nonqualifying writes and unsupported placements. The
first end-to-end trial covers a complete local raw singleton, without
dedup, transforms or quorum placement; it does not change ordinary
close into a deferred `fsync` error or require a second request to arrive.
Before a product writer can emit the new form, use a durable required
feature so an older writer refuses it. Older formats remain readable
without a rewrite. A new layout seen without its feature is an error.

The filesystem owns the wire layout and the visible interval. A typed
reference must lead manifest construction, raw and mounted recovery,
scrub, quota/accounting and reclaim to the same exact object. A live or
snapshot root keeps the whole backing object charged and protected until
its last reference is gone; it does not charge a second allocation for
reference-only growth. Fresh layout admission uses the ordinary member
barrier and readback. Missing, damaged or wrongly placed predecessors
are errors, not holes. Access with another dataset, inode, generation or
birth cannot satisfy this reference. A cut before selected publication
leaves the previous view; a successful file and directory sync must
reopen the selected successor with the retained prefix and zero gap.

Start with a fixed maximum of 16 KiB for the initial body; it must fit
within one logical chunk. A small machine reads and verifies one bounded
body, with no extra retained cache or scan on the close path. A large
machine still spends one serial barrier on an independently arriving
dirty close. Body and reference counts should scale with written data
and changed mappings, not sparse EOF, open handles or retained roots.
Keep retention bounded by the existing root protection/space rules.

First prove the prefix, zero-gap, shrink/grow and protection transitions
and check the mounted writer, fresh writable opener and both read passes.
Exercise write, barrier and readback failure, wrong or missing receipt,
partial overwrite, clone/snapshot pins, retirement after the last root,
and older-reader refusal. Use a matched 32,768-file prefix on the
same 2 GiB Linux guest and raw member, then the whole archive with the
same file/directory syncs, exact owner cut and guest cut, as well as a
fresh standard OpenZFS comparison. Do not keep a new layout based on
object counts: reject it unless timed extraction through final sync or
both timed read passes improve by at least 10% in the median of matched
pairs, the quietest pair confirms the direction, and the remaining phases
do not materially regress. The product parity and complete recovery gates
remain separate and mandatory.

**Trial result: keep the chunked layout.** The same optimized CLI
(`tidefs/tidefs@d8fc7b72`, a private trial) ran control, marked, marked,
control, control, marked. The only arm difference was a required feature
in both Pool labels on the initial write. Each arm attached a fresh 12 GiB
raw member on an identical two-vCPU, 2 GiB Linux 6.8.0-147 guest, with QEMU
`cache=none` and `aio=threads`. It ran ordinary buffered FUSE with `noatime`.
The last directory `fsync` was followed by an exact owner kill (exit 137)
and then a guest kill. A fresh writable import verified all 34,582 paths,
eight symlink targets, and 239,782,833 bytes in 32,768 files in each of two
passes. Modification times matched before the cut and on both passes.
All six arms exported cleanly. This was guest loss, not physical power loss.

| Phase | Control median (s) | Marked median (s) | Median paired change |
| --- | ---: | ---: | ---: |
| Extract through file and directory sync | 173.63 | 181.89 | 3.81% slower |
| First list, `lstat`, and read | 48.03 | 47.19 | 1.74% faster |
| Warm list, `lstat`, and read | 45.17 | 46.98 | 3.55% slower |
| Fresh writable import to readiness | 10.04 | 9.17 | 7.84% faster |

The quietest adjacent pair, selected by the lowest share of host CPU ticks
spent in steal across both arms, also took longer through
sync (173.08 vs. 179.67 s). During extraction the guest completed fewer
reads (median 27,258 vs. 23,720) and wrote fewer sectors (1,018,544 vs.
965,568), but still completed about 33,000 flushes in both arms. These are
guest block counters, not physical device commands. The separate 128-file
smoke found the new frame on disk and showed the older unmodified CLI
refusing the marked Pool without changing either label or issuing a write
or flush. It did not qualify mounted sparse mutation, clone/snapshot pins,
or eventual reclaim. The marked format did not meet the prefix gate, so no
full-archive or format qualification followed. No runtime change shipped.

Paired run log SHA-256:
`64c59ac4dac185e3f81932483ade624fc1e361ffe784c4e04f8e09b57f56fe18`.

### Data, memory, and execution

| Unit | Start with | Change when | Preserve |
| --- | --- | --- | --- |
| Read and write buffers | Borrow an aligned slice or bounded scratch. Execute one short request inline where it cannot stall dispatch. | Gather adjacent verified ranges for a stream. Share an in-flight read for identical immutable dependencies. Use leased scatter/gather buffers for independent large operations. Break batches on deadline, conflict, memory limit or barrier. | A retained byte has one physical charge and all required users. No copy just to cross a layer. Direct, mapped and buffered I/O observe one ordered view. |
| [Integrity and transforms](../../crates/tidefs-local-object-store/src/pool/transform_pipeline.rs) | Verify the exact smallest authenticated unit. Use the software implementation without a dispatch hop for short inputs. | Batch independent units into vector or parallel work when saved compute exceeds dispatch and scratch. Use compression only as allowed by policy and only retain an encoding with net space benefit after framing. Split a hot patch from a cold large record when read-modify-write dominates. | Verify the same digest domains and bind codec, key epoch, range and birth. A whole-record digest cannot validate a partial read by itself. A transform, dedup hit or accelerator is never a substitute for verification. |
| [Cache](../../crates/tidefs-cache-core/src/governor.rs) | Bypass one-pass streams. Keep small, reused metadata and verified data close to the reader. | Size retention by avoided service per charged byte, including kernel hits, displaced pages and fill. Shard hot queues by device or NUMA locality. Consider peer or secondary tiers only when cheaper than the verified origin. | Enforce dataset, Pool, host and cluster budgets, including borrowed bytes. Withdraw clean copies first. A stale grant, key, generation, pin or digest disqualifies a hit. |
| [Conflict control](locking-audit-recommendation.md) | Inline the uncontended case. Keep a short ordered list of live conflicting intervals. | Index by dataset and object, then use an interval tree augmented with maximum end when comparisons dominate. Partition a hot object by nonoverlapping ranges. Return to the list after drain. | Hold a whole operation's conflict set or none. Preserve ordering across overlap, truncate, snapshots and barriers. Prevent writer starvation. No owner lock over a media wait. |
| [Scheduling and writeback](transaction-writeback.md) | One bounded lane can do useful work. Seal on oldest age, bytes, an explicit barrier or credit pressure. | Under backlog, use byte- and operation-limited fair turns per active dataset. Increase parallel preparation only while independent work completes faster. Reduce depth on tail stalls. Use per-device queues and local memory on wide hosts. | Keep separate reserves for completion, control, selection, replay and reclamation. Seal a finite prefix for a sync. New writes cannot extend the caller's wait indefinitely. |

### Physical storage and distribution

| Unit | Start with | Change when | Preserve |
| --- | --- | --- | --- |
| [Free space and inventory](../../crates/tidefs-local-object-store/src/store/raw_inventory.rs) | Append into a verified run. Record a few free runs in order. | When fragmented, use bitmaps within bounded regions and index available bytes, largest aligned run and contiguous recovery space above them. Change only affected pages. Return to runs after coalescing. | A positive summary is a hint until exact reservation. Never mark a held birth free. A hole in an append prefix is not an independently replayable range. |
| [Placement](../../crates/tidefs-placement-planner/src/lib.rs) | Direct sole eligible target or bounded scan over a small roster. If all devices are required, there is no subset search. | For interchangeable parts under nested limits, [cache the largest payable sizes](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#avoid-a-scan-for-every-size) in each subtree. Split by weight within feasible counts. Update changed paths. Check crossing constraints separately. | Check complete assignments and reserve at the leaves. Exhausted probe budget means retry or bounded slow search, not proof of no space. Never move committed reads with the rank. |
| Journal, [inventory selection](../../crates/tidefs-local-object-store/src/store/raw_receipt_selection.rs) and reclaim | Use direct ordered selection for small changes and a short replay tail. | Share preparation across ready independent changes. For sustained load select finite replay segments, checkpoint changed paths and retire covered work. Trigger fold from remaining replay and recovery credit, not a periodic full scan. | Preserve selection order, acknowledged prefix, predecessor and snapshot pins. Cap replay by records **and** bytes. Throttle admission before checkpoint or recovery can no longer finish. |
| [Scrub, repair](ec-restoration-service.md), packs and relocation | Walk receipts in bounded batches. Copy from a verified independent survivor. | Group by device and stripe to reuse reads. Choose survivors by shared bottleneck and policy. Prefer regions returning usable runs per unit of copied live data. Increase repair share as exposure grows. | Verify complete replacement before selection. Keep the old source through terminal custody. Count rebuild, pack retirement and newly reusable space separately. |
| [Remote execution](../../crates/tidefs-transport/src/backpressure.rs) | No remote work in local mode. In a cluster send an exact operation to its current owner and only the required targets. | Pipeline a bounded window per route. Coalesce small messages within a deadline. Use local reads under a valid view, otherwise fetch from a verified replica. Cancel speculative reads when their cost exceeds saved wait. | Limit bytes in flight by receiver credit and directed link budget. Keep control service independent of data saturation. Drain late completion even after client timeout. Deduplicate retries by operation identity. |

### Worked choice: a dense leaf can still be a bad switch

An ordinary [volume region](../../crates/tidefs-pool-runtime/src/volume_root_wire.rs)
covers 256 blocks of 4 KiB. A span in `volume_map_wire.rs` uses 72 bytes.
For `n` isolated whole one-block objects, compare `72n` with a 32-byte
occupancy bitmap and `64n` bytes of ordered key/digest pairs. With equal
framing the latter saves bytes only above four entries. For 128 entries it
saves 992 bytes. Yet both forms might occupy the same number of aligned
sectors. One 128-block run needs just one span. A subrange of a larger
object needs its offset. Neither qualifies for that shortcut.

On an eligible packed leaf, check the bitmap width, population, canonical
order and exact length. Use the rank of the requested bit to find its
reference. Do not expand 256 slots to serve one read. Keep long runs in
span form. Reconsider the encoding of the edited leaf, not the volume.
Use the same occupancy primitive for another caller only if its slot and
reference semantics agree. This is a candidate, not an instruction to ship
a new encoding on the strength of the byte calculation.

[AdaptiveRegion.v](../../proofs/local-root/AdaptiveRegion.v) proves logical
pack/unpack agreement in both directions, including holes, the byte
crossover, and the fit/refusal rule. It bounds accumulated optional change
cost by the initial objective under **fixed** costs and a strict improvement
margin. It does not prove a packed wire decoder, real cost estimates, or
stability under changing demand. See the [directory](../../proofs/local-root/DirectoryRepresentation.v)
and [dirty map](../../proofs/local-root/DirtyVolumeMap.v) models for existing
representation and changed-path obligations.

### Separate indexing, rewriting, verification and transfer

The [volume allocation comparison](../../validation/standalone-zvol-read/README.md#compare-allocation-sizes)
found opposite effects at 4 KiB and 128 KiB. Smaller allocations cut work
on a short read, but a long read needed many more member calls. The [file
trace](../../validation/performance/hosted-singleton/BUFFERED-SEQUENTIAL-READ.md)
found 512 fetches of the same manifest in one 64 MiB pass. Keeping that
manifest helped but did not close the throughput gap. Measure the mapping
path separately from the bodies. A larger cache cannot fix a unit that costs
too much even on its first decode.

| Decision | Owner and rule |
| --- | --- |
| What locates a byte? | The engine owns its map and stable logical coordinates. A run, bitmap or tree entry resolves to an immutable reference plus offset. Changing the index need not rewrite the payload. |
| What must a write replace? | The range editor returns exact changed pieces and reusable slices. The encoder sets the minimum independent rewrite unit. Don't read adjacent bytes unless preserving them actually requires it. |
| What must a read verify? | Pool checks the entire independently authenticated unit covering each requested slice. Compression, encryption, erasure geometry and the selected integrity contract may impose a larger unit. |
| What travels together? | The executor combines compatible adjacent physical reads within memory, latency and route limits. A single transfer may contain many independently checked units. Transfer success never replaces verification. |

**Edit.** Use checked half-open byte intervals at the shared boundary. Keep
file EOF, unwritten grants, partial writes and truncate in the filesystem.
Keep alignment, capacity, discard and allocated zero semantics in the volume
engine. A gap, a reserved zero range and a written zero can read alike but
have different obligations. Keep those states through splits and merges.

For an edit `[a,b)`, find the first span ending after `a` and the first span
starting at or after `b`. Preserve a left prefix and a right suffix, even if
both come from the same reference. A slice starting at `x` of a span starting
at `s` keeps object offset `old_offset + (x - s)`. Check both logical and
object bounds before updating. Merge adjacent slices only if their full
reference, interpretation and object coordinates agree. A hole of any size
costs no per-block entries. Use binary search and a single splice for one
edit to a small leaf. Merge a sorted set of nonoverlapping final edits with
the old leaf in one pass for a batch. Order overlapping edits by the owning
transaction before sorting. On a tree, descend only affected paths and keep
untouched subtrees. Return **retirement candidates**, not permission to free.

Start with [volume span replacement](../../crates/tidefs-pool-runtime/src/volume_ranges.rs)
and its [slice proof](../../proofs/local-root/VolumeRanges.v). The [file
writer](../../crates/tidefs-local-filesystem/src/content.rs) uses the recorded
chunk size for existing coordinates. Never reinterpret old chunk indices at
a new size. Convert only through verified byte ranges. Until a file mapping
can represent a retained slice, charge its actual full-chunk rewrite. Likewise
`payload_limit` in [Pool Runtime](../../crates/tidefs-pool-runtime/src/lib.rs)
distinguishes ordinary from replicated volume apply. Replicas must agree on
the selected layout, not recompute it from local read heat.

**Example.** A write to block 5 of one 16-block immutable object can leave
`[0,5)` at old offset 0, a new object for `[5,6)`, and `[6,16)` at old offset
6, in block units. This saves an old-body read during an aligned overwrite.
It neither permits authenticating only block 6 of the old object nor returns
the overwritten space to the allocator. A snapshot can still name all 16
blocks. Count the resulting retention and read amplification before deciding
to repack. Do not copy the other 15 blocks just to restore a single span.

### Choose verification units inside a packed allocation

**Proposed on new writes.** Start with plain, independently verifiable
extents. Bind a bounded, ordered partition to the selected mapping following
[exact extent authentication](foreground-storage-redesign.md#authenticate-an-exact-extent-with-one-payload-hash).
Bind the object, allocation birth, offsets, lengths, transform parameters and
expected digests. Check complete coverage, canonical order and no overlap.
A reader must authenticate the relevant partition entries and physical
framing before trusting slices. Preserve full-record checks wherever the
selected evidence requires them. Never use a partial hash to satisfy a
whole-record promise. No separate untrusted digest table or carrier bypass.

Choose only at creation or a funded rewrite. Use a single legal whole unit
for a cold object when it fits. For persistent mixed demand, consider a
bounded binary subdivision of one run, down to its legal unit boundaries.
No split may cross an indivisible authentication or transform group. Let
`B` be the number of fixed-size descriptors that fit after reserving framing
and shared proof bytes. Exclude an option if it cannot be independently
verified. For node `r` and at most `b` descriptors:

```text
best(r, 0) = infeasible
best(r, b) = min(whole_cost(r),
                 best(left, i) + best(right, b-i) for 1 <= i < b)
```

A leaf has no split. Exclude infeasible terms; if all fail, keep an already
legal plan or refuse before admission. First try an unconstrained bottom-up
minimum with its descriptor count in linear time. If that exceeds `B`,
use the bounded recurrence only if its worst-case `O(nodes × B²)` work and
`O(nodes × B)` space fit the planning budget. Store the winning split for
reconstruction. Prefer an unchanged legal choice on ties. Do not run this
search per read, per idle region or under a publication lock.

For a fixed trace, count once per request and unit touched, not once per
requested block. Include per-unit verification setup, bytes processed and
metadata costs in a common unit. For illustration, charge one for setup plus
one per block verified, with no cache hits. Read four adjacent blocks once,
then read only the first block eight times. A single unit costs `9 × 5 = 45`.
Two halves cost `9 × 3 + 3 = 30`. Splitting only the first half costs
`9 × 2 + 2 + 3 = 23`, less than four singleton units at 24. With only the
stream read, the single unit wins at 5. This is a calculation, not timing.

[VerificationUnits.v](../../proofs/local-root/VerificationUnits.v) checks
feasibility and minimum cost among legal subdivisions for these **additive**
prices and a descriptor limit. The proof assumes exact child coverage and
legal independent units. It does not certify the codec or predict latency.
Shared transfers, proof pages, cache eviction and queue waits can change
the ranking. Reprice the complete reconstructed plan with those effects,
including write cost and eventual retirement, before a switch. Never change
the corruption boundary of an existing allocation to fit a cost estimate.

**Read.** Pin the exact view. Obtain each distinct manifest page and range
proof once within the bounded read window. Key any reuse by authenticated
identity, revision and extent lifetime, not simply by file offset. Resolve
logical slices to verification units, merge duplicate checks, then sort by
member and physical address for bounded transfers. Retain the output offsets
and error boundary of each request. Verify every required unit before
exposing its bytes. Release pins only after the final completion, including
on cancellation. No cached proof certifies current media to scrub. Check the
[existing mapping reuse conditions](foreground-storage-redesign.md#reuse-one-authenticated-mapping-leaf-for-adjacent-reads).

## Control the total cost, not one counter

Use bounded counters at the resource owner. Track active regions only.
Record offered and completed work, age of the oldest request, bytes and
operations by class, retries, touched pages, verified bytes, copies, media
and link work, barriers, and outstanding replay and retirement. Sample
hot regions from the requests the owner already sees. Evicting a sample
loses an opportunity, never an obligation. Keep inactive datasets cold.

1. **Limit first.** Compute remaining credits separately for memory, CPU
   work, pending bytes, slots, device ranges, barriers, links and recovery.
   Debit shared resources once, including overlap between old and new forms.
   The candidate must fit *each* limit and leave the [service reserves](deferred-service-budget.md).
   Spare cores cannot compensate for a full log or a blocked device.
2. **Compare one change.** For optional work use the existing
   [marginal payback rule](adaptive-marginal-payback.md). Over a bounded
   horizon compare the same offered demand with the active policy and with
   one change. In one unit, such as total caller wait, require conservative
   savings greater than conversion, displaced work, cleanup and uncertainty.
   Count costs already in the observed wait only once. Check throughput,
   per-class p95 and full drain separately. No matched evidence means keep
   the legal incumbent. Calibrate offline where trials on the live path
   would cost more than the decision.
3. **Avoid oscillation.** Use two fresh comparable windows for optional
   promotion. Spend the evidence once. Keep distinct entry and exit bands
   and a minimum residence covering the estimated recovery of conversion
   cost. Limit conversions by bytes per resource per window. After a load
   reversal, suspend the optional work and pay for a reversal under the
   new conditions. Under memory pressure shed disposable state immediately.
   Never delay a safety action, mandatory split or writer fence for a timer.
4. **Account through recovery.** Include old pages held by readers, pending
   operations, aborted work and every required retirement. Stop optional
   changes when debt rises across windows or the oldest runnable request
   misses its service allowance. Report the limiting resource, active form,
   reason for change or refusal, and unsettled debt through existing status
   and diagnostics. Do not log a decision per I/O.

For example, increasing batch size can lower the barrier count but extend
pin lifetimes, exhaust the last reusable run, and stall a sibling's sync.
Charge the overlapping generations before sealing. Reject the increase if
it consumes the sibling's progress reserve. Do not let a cache controller
claim the same released memory for a speculative fill.

### Bound unused memory across workers

At `d9d221b27` the [Linux host policy](../../crates/tidefs-cache-core/src/mounted_ram.rs)
can assign one 40 MiB slot to a mounted Pool or split it into 128 KiB
cells for managed block readers. The [governor](../../crates/tidefs-cache-core/src/governor.rs)
budgets mounted read retention. [MountedRamSlots.v](../../proofs/local-root/MountedRamSlots.v)
checks that division. A free cell does not fund dirty writes, ublk request
buffers or the scratch needed to finish a sync. A managed reader is not an
ordinary writable volume.

For [shared payload memory](transaction-writeback.md#share-memory-without-weakening-direct-io),
start with exact charges on one host. Deduct fixed reservations, including
any existing cache slots. Within the remaining budget, count the memory
needed to finish admitted work as busy. Count physical pages once, including
rounding and retained backing storage. Charge a simultaneous copy separately.
Keep Pool and dataset limits in force. A worker cannot spend one dataset's
credit for another. Do not promise a limit on process RSS or kernel memory
from an allocator budget.

Use the central balance directly on a small host. If contention on that
balance limits useful throughput, let active workers keep small local
balances. Pick **one** host maximum `S` for idle credit. Divide it among
active accounts, not configured queues. Give new accounts zero until there
is room. For example, 1 MiB divided equally among 64 active accounts allows
16 KiB each. With only four active, each could keep 256 KiB. These are caps
on unused credit, not allocations or limits on request size.

```text
central free + sum(busy + idle) = flexible budget
idle[i] <= allowance[i]            sum(allowance) <= S
```

1. Spend local idle credit first. If short, ask for the difference and
   refill only from what remains, up to the allowance. If the difference
   fits but the refill does not, admit the request anyway. Never partially
   debit on refusal. Acquire all applicable limits for the same operation.
2. When the last user releases a buffer, keep at most the local allowance
   idle and return the excess. Charge pins, reserved completions and unconfirmed
   returns as busy. Keep the grant identity live until the host accounts
   for that return exactly once. A timeout is not a release.
3. If one worker is short while others hold idle credit, stop refills and
   recall idle balances. Trim before redistributing an allowance. Serialize
   recall with local spending. Retry against fresh balances outside the
   Pool owner. A stalled worker can delay a recall. Never issue its credit
   again on suspicion of death. Skip optional retention before parking new
   requests. Keep completion capacity available to the original holders.

[WorkerCredit.v](../../proofs/local-root/WorkerCredit.v) checks conservation
on take, release and trim. At a fixed instant, if idle peers alone prevent
admission, the shortfall is at most `S` and a complete recall suffices.
This assumes serialized transfers, valid releases and a funded allowance
split. It does not bound busy bytes by `S` or prove that recall will finish.

The local hit is constant work. A full recall visits every active account.
Keep one bounded list of borrowers and combine concurrent recalls. Grow
local allowances only when fewer central transfers repay that cost. Trim to
zero under pressure or if recall stalls outweigh the savings. With multiple
hosts, each funds its own buffers. Returning sender credit does not imply
that the receiving host released its copy.

#### Charge the carrier before offering worker credit

Do not size the writable volume path as queue depth times maximum transfer.
That would reserve 64 MiB of payload buffers at the default depth on the
measured device. It would also miss the file receiver and the bytes still
needed after the block request has left its queue.

At `0c2830283` the two carriers handle incoming bytes differently:

- The [FUSE session](../../crates/tidefs-fuser/src/session.rs) allocates
  one reusable `16 MiB + 4096` byte receive buffer per running loop. Charge
  its capacity even when few pages are resident. A deferred request that
  keeps a separate copy needs its own charge before reusing the buffer.
- The [ublk runtime](../../crates/tidefs-block-volume-adapter-ublk-control-runtime/src/lib.rs)
  requests `max(64, 2 × queues × depth)` ring entries and maps a
  [command array](../../crates/tidefs-ublk-abi/src/lib.rs) per queue.
  Count the actual rounded mappings and tag state. The [data loop](../../apps/tidefs-block-volume-adapter-daemon/src/ublk_control_open/data_queue_io_loop.rs)
  grows one transfer buffer as needed and reuses it across tags. Budget
  for its largest allowed transfer before exposing the disk, not just
  for the prefix used by the last write. Count each concurrent buffer if
  dispatch becomes parallel. Keep the kernel's outstanding I/O separate.

The host must fund these commitments before dividing the remaining bytes
among workers. A buffer growing within its reservation consumes that credit
once. Charge any overlap with its old backing during growth. A request can
finish while its dirty data, completion or retry still holds memory. Return
the corresponding credit only when that use ends. If a smaller configuration
is needed, negotiate it before attachment. Never split an admitted write or
weaken its sync guarantee to make it fit.

**Installed Linux control, not a capacity limit.** On `0c2830283`, each
fresh 512 MiB cgroup ran the driver script, CLI and owner on Linux
`7.0.0-44-generic` x86-64. Create one 128 MiB file-backed member and one
8 MiB named volume. Import the root with FUSE, wait for status, then attach
the writable volume with one queue. Both `max_hw_sectors_kb` and
`max_sectors_kb` reported 1024. Run one buffered writer per carrier.
Start each pair together, write distinct data, then `fsync` both
descriptors before the next pair.
Use 4 KiB, 1 MiB and 4 KiB at offsets 0, 1 MiB and 2 MiB. Check the data
and zero gap, detach, export, reimport, reattach and check again.

Medians in KiB over depth orders `1/8/64`, `64/8/1`, `8/1/64`. Sample
`Pss_Anon` from `smaps_rollup` after 150 ms at each boundary, summing
the owner and foreground attach client while present. Attach cost is the
paired increase over FUSE alone. The last column is `memory.peak` for the
whole cgroup through the second export, not another charge to add.

| Depth | Attach cost | After first pair | After 1 MiB pair | After detach | After reopened reads | Group peak |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 2,176 | 5,608 | 13,740 | 10,928 | 6,860 | 34,992 |
| 8 | 2,164 | 5,592 | 13,764 | 10,948 | 6,864 | 35,388 |
| 64 | 2,184 | 5,632 | 13,760 | 10,904 | 6,860 | 35,296 |

All nine runs passed both readbacks and exports without a cgroup memory
event. The samples include both carriers and can include memory retained
by the allocator. They cannot identify a leak or establish that a
full queue fits. Repeat with held completions and concurrent transfers.
Compare live charges with allocation lifetimes, not with resident memory
alone. Test [large imports](../../validation/sustained-mirror-zvol/README.md#memory-at-mirror-readiness)
separately before claiming a small-node minimum.

#### Separate queue occupancy from bytes awaiting sync

Keeping just one block write in flight did not make a 4 MiB burst cheap
in memory. With one or 64 writes outstanding at a time, the owner and
attach client still held about 22 MiB of anonymous memory after both
syncs. Limit outstanding **bytes through publication** separately from
device tags. A free tag says nothing about a dirty copy it left behind.

Repeat the `0c2830283` setup above with one depth-64 queue. Use 64 writer
threads with separate aligned buffers. Give each a distinct 64 KiB direct
write at a 128 KiB stride on the same volume. Keep the input and number
of threads fixed. Change only how many writers can enter `pwrite` at once.

1. Write 4 KiB to a new file. Wait for idle FUSE and block counters. Pause
   the foreground Pool owner on the disposable guest. Issue the first set
   of volume writes. Require the device's `inflight` write count to equal
   the requested concurrency. Start file `fsync` and require exactly one
   request waiting on the only FUSE connection. Check both again after
   150 ms, before resuming the owner.
2. Time from resume to file sync return and separately from resume through
   volume `fsync`. Admit another block write on each return until all 64
   have run. Sync the volume once after all writes return. Check the file,
   every written range and every zero gap before export and after reimport.

Medians over `64/8/1`, `1/8/64`, `8/64/1` with fresh media. Pending and
synced are `Pss_Anon` in KiB as above, with synced sampled 150 ms after
volume sync. Peak includes the driver and runs through the second export.

| Initial writes in flight | Pending KiB | Synced KiB | Peak KiB | File sync ms | Through volume sync ms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 5,388 | 22,840 | 52,612 | 12.478 | 81.905 |
| 8 | 5,388 | 22,816 | 52,856 | 12.852 | 77.453 |
| 64 | 5,396 | 22,860 | 52,844 | 12.664 | 74.268 |

In three additional controls with no block writes, median synced memory
was 5,532 KiB and file sync took 12.327 ms. With 64 outstanding, Linux
still reported 62 or 63 writes in flight when sampled after file sync.
All readbacks passed. These paused bursts show that the file could make
progress. They do not measure steady-state fairness or attribute retained
memory to a specific buffer. To check a proposed admission limit, hold
the byte count fixed and trace each charge through release, including
copies kept after a request returns. Compare the same run without pauses
before drawing latency conclusions.

### Let smaller requests pass a waiting sync

At `5ddbb7103` [mounted volume preparation](../../crates/tidefs-local-filesystem/src/lib.rs)
uses tickets for equal permits. Keep that simple queue for equal costs.
The [mixed preparation trial](../../validation/mounted-volume-preparation/POOL-WRITEBACK-CREDITS.md#mounted-control)
showed that a file sync and a volume flush could occupy both permits. It
did not test different memory demands or prove starvation. The proposed
host budget must handle both bytes and execution slots. Always running
whatever fits can spend every partial return before a large sync fits.
Strict arrival order instead stalls work that could use spare capacity.

For each independently funded budget, protect **one oldest ready request**.
It must fit the configured limits and lack only credit. Resolve ordering,
remote dependencies and conflicts [outside this queue](foreground-storage-redesign.md#wait-on-the-dependency-not-in-the-owner).
Do not let a waiter hold a worker, a partial grant or the Pool lock. Keep
the credit needed by existing holders to finish or fail separate. A sync
covering work already accepted must have a funded route to completion.

1. On contention, stop local refills, recall idle balances and serialize
   admissions against the host ledger. Count only confirmed returns.
   Include every overlapping limit in one decision. Two Pools sharing
   host memory cannot protect separate heads against the same free bytes.
2. Admit the head first when it fits. Until then, a later ready operation
   may pass only if, for **every** resource, its charge is at most
   `max(0, free − head demand)`. Debit all charges together or none.
   Recheck the head on every return before releasing the admission lock.
   This grants preparation credit, not permission to publish out of order.
3. If the head loses its dependency or price assumptions, remove its
   protection and revalidate outside admission. Cancel a waiter exactly
   once. After issue, cancellation does not return credit. Resume local
   refills only when no protected waiter remains.

For example, a sync needs three pages and one slot. With two pages and two
slots free, a job needing only a slot may run. A one-page job must wait,
even if it usually finishes quickly. When the third page returns, grant
the sync without waiting for the other slot.

[WorkerCredit.ReadyHead.same_shortfall](../../proofs/local-root/WorkerCredit.v)
checks that, for each fixed demand, the remaining shortage equals the
initial shortage less actual returns, floored at zero. No larger immediate
charge preserves that property. This bounds interference from new grants,
not elapsed time. It assumes valid returns, atomic accounting and a stable
head. A held device can still delay a return indefinitely.

Start with FIFO and a bounded look ahead on contention. After checking
the head, test at most `k` candidates against `d` limits each per turn.
On a small host use `k = 0` if scanning costs more than the work it admits.
On a busy host rotate the scan cursor across active queues without moving
the head. Keep independent budgets local to their hosts. Do not trade a
host queue for a global queue across sites. Fall back to FIFO if scanning
hurts sync tails or drain. Never relax the head's credit check to save CPU.

## Switch without splitting authority

**Disposable state.** Derive an index, read window or queue from a pinned
view. Publish it only if the binding is current. Readers retain the old
view until they finish. Drop stale projections. Move a live lock or queue
only after freezing admission for the affected keys and transferring all
waiters in order, or drain first. Never race two independent grant tables.

**Durable state.** Encode the actual representation in the authenticated
page, not the heuristic or machine type that chose it. One reader validates
all live forms and rejects unknown tags, invalid ranges, holes disguised as
missing references and ambiguous encodings. The writer reserves the entire
changed path, builds immutable pages off to the side and verifies the exact
post-edit logical result. Recheck the input view, reservations and authority
at selection. Select the new paths and retirement obligations together.
Use [the existing publication rule](../../proofs/local-root/IndependentPlacementCommit.v).
A cut before selection leaves the prior view plus any independently durable
replay. A cut after selection requires the named successor. A broken selected
page is an error, not permission to guess a format or revert an acknowledged
edit. Pinned old readers and snapshots retain their own paths.

Bound conversion by one region and its ancestor paths. For a larger job,
commit a cursor and disjoint completed ranges with each step. An interrupted
job resumes from that record. If edits overlap, revalidate that range, not
the entire dataset. Budget the worst case including a full split path,
failed preparation, and drain. If the required transition cannot fit on a
small host, reduce the region or stream the work. Do not require a second
in-memory copy of the object or a global pause to change a leaf.

## Scale the authority as well as the data path

**Small single node.** Start with local calls, no peers, a compact catalog,
one executor and scratch sized for the largest admitted *step*. Before
exposing a writer, budget one foreground step, a completing sync, and bounded
recovery with caches empty. Account for the peak overlap, not the sum of
idle allocations. Refuse an impossible configuration at open. Cold objects
cost on-disk records, not tasks, threads, or preallocated queues. Keep upper
levels and hot leaves only as budget permits. Cold reopen must be able to
verify the bootstrap and stream the outstanding replay under the same limit.

**Large node.** Partition work by independent dataset and key range, then
place workers near the relevant memory and device queue. Do not copy whole
request payloads to migrate work. Combine disjoint deltas at the existing
ordered Pool frontier. If two edits started from the same parent, recheck
their read sets and apply both to the current successor or retry. Publishing
two complete replacement roots loses one edit. Measure time waiting for the
owner, selection and the slowest required device separately. A single hot
key still serializes its conflicting edits. Batch compatible edits and serve
readers from a pinned version instead of adding writers to that key.

**Multiple datacenters.** Compute the required communication from the
failure and acknowledgement contract. Start with one fenced owner per
admitted authority domain. Cache the verified route and topology by epoch.
Keep a compact upper index of failure domains, with device detail at the
responsible nodes. A normal write sends exact, idempotent work to selected
targets and the responsible decision group. Do not contact all nodes to
find free space, broadcast every small write, or delegate policy to the
receiving node. A remote placement request names the exact reservation,
incarnation, term, ranges and operation. Validate at the last point that can
mutate media or publish. Distinguish a missing reply from a failed operation.
A local read needs proof of a current or explicitly pinned view. A reachable
minority with complete bytes cannot issue a new writer grant.

On the present format, one Pool selector remains a ceiling on independent
commits. A lock split alone cannot remove it. If batching leaves that ceiling
binding, the next design to prove is **partitioned publication**:

1. Keep a small, strongly ordered Pool directory of publication groups,
   authority epochs, dataset bindings, and disjoint reserved allocation
   ranges. Keep it off the steady data path. A single group collapses to
   the ordinary local case. A group is internal, not a new product object.
2. Each group orders its own typed-root changes, receipt namespace, log,
   pins and retirement within those grants. Recover by the selected directory
   and each referenced group's committed frontier, not the highest unrelated
   generation. A group cannot spend a sibling's credit or reclaim its pages.
   Do not issue independent grants over a shared append tail or reuse one
   group's receipt counter in another.
3. Start with whole datasets. Split or merge groups only at a drained,
   verified handoff. Seal the old frontier, reconcile outstanding operations,
   fence the old writer and allocator downstream, then publish the new
   directory binding and bootstrap references together. A lost decision
   blocks both sides from guessing. Preserve old references through pins.
4. Keep each atomic operation in one group until cross-group commit has a
   checked protocol. For instance, keep both parents of rename in one
   filesystem authority. Require a [consistent cut](mixed-dataset-recovery.md#which-roots-were-current-together)
   for Pool export, shared snapshots and device removal. Forbid a split if
   it would make an existing required operation impossible. Never approximate
   atomicity by a sequence of independent successes.

This changes recovery and allocation authority. It is not a switch to enable
with a tuning flag. The current [lock and fencing design](locking-audit-recommendation.md)
remains the limit until the group protocol handles lost replies, partition,
rejoin, simultaneous transfer and retirement, including an old writer with
outstanding device work. Keep the software path sufficient without RDMA,
accelerators, or synchronized wall clocks.

### Hand off a physical grant

Test one group before partitioning. The decision group orders changes of
owner, records the committed frontier and resolves retries. A node enforces
the exact grants on its members. An owner may plan locally inside a grant,
but it cannot acknowledge a result without the required durable targets and
the group's decision. Neither a majority of voters nor possession of all the
bytes proves that the outgoing writer can no longer change those bytes.

For example, the old owner can write payload range 0 and selector 9. The
replacement gets payload range 1 but uses the same selector. Removing the
old grant prevents new submissions. It does nothing to a selector write
already accepted by the device. An empty queue checked *before* removing
the grant has the opposite problem: another selector write can still enter.

1. **Freeze the scope.** Order one transfer against the outgoing holder,
   incarnation, grant serial and exact committed predecessor. Block competing
   transfers. Derive the ranges the replacement will read, mutate or rely on,
   including retained roots, allocator state, receipt counters, labels and
   selectors. Resolve aliases to the same physical member and affected units.
   A discard, reset or shared append pointer can affect more than the data
   interval. Unknown scope means no overlap exemption.
2. **Close admission at each affected member.** Start with a single accepting
   owner per physical domain. Serialize checking the serial and recording the
   outstanding operation with raising the durable closed-through serial.
   Record before handing work to any queue that can still change media.
   A [transport check](../../crates/tidefs-transport/src/write_gate.rs) against
   the [current fence](../../crates/tidefs-cluster/src/write_fence.rs) can
   reject early but cannot close a path that bypasses it. If another route
   can still write, require its own effective fence or refuse transfer.
3. **Drain conflicts.** Collect exact terminal results for all overlapping
   old commands, including earlier serials and retries. Do not equate cancel,
   lease expiry, process exit or a lost reply with terminal I/O. After a
   restart prove both the floor and the fate of pre-crash commands. Without
   that proof keep the whole affected scope unavailable. A now-disjoint
   pending operation still owns its range and completion resources. Recheck
   before expanding the new grant or reusing the range.
4. **Recover, then grant.** Reconcile the selected frontier and outstanding
   operation IDs after the last possible old effect. Check the dataset loss
   envelope again. Bind the member evidence and exact recovery result to the
   successor decision. If the reply is lost, resolve it from the decision
   group before another transfer. A returning member cannot lower its floor.
   A partition may block a handoff without blocking unrelated groups.

[PhysicalGrant.v](../../proofs/local-root/PhysicalGrant.v) complements the
[holder drain model](../../proofs/cluster-delegation/README.md). For one
fixed physical scope, `exact_cut` proves that excluding new conflicting old
submissions **and** clearing outstanding conflicts is necessary and sufficient
for every future queue state to exclude them in the model. `drained_floor`
gives a sufficient serial check. This assumes a complete grant inventory,
monotone enforcement and truthful terminal events. It does not prove a
device fence, a quorum protocol or that an earlier write was committed.

Use a bounded list of physical intervals for small grants. For many active
commands index by member and start with subtree maximum end; include shared
control records explicitly. Compare against a full scan on transfer. Charge
index maintenance on ordinary writes and measure handoff pauses. A coarse
whole-member drain is the safe fallback when exact tracking cannot fit.

### Stream placement receipts during mirror import

**First implementation task.** Change how the Pool gathers receipts, not
which receipts it trusts. On the [instrumented two-writer mirror](../../validation/sustained-mirror-zvol/README.md#three-receipt-scans-dominate-owner-open),
checking the receipt inventory and its generation ceiling took 13.106 s
of an 18.814 s open. The two runtime opens together took under 2 ms.
Caching decoded dataset roots cannot recover those seconds.

At `1fcd0f3c5`, each [direct device](../../crates/tidefs-local-object-store/src/device.rs)
lists all keys, filters for placement receipts and collects their payloads
before [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
reduces them. The probe, writable preflight and writable open each do
this. Keep those phases separate in the first change. It requires no new
on-disk format and no assumption that a prior phase still has authority.

1. In `max_valid_placement_receipt_generation`, start with two plain
   members, each eligible for `single_raw_receipt_store`. Use the same
   receipt-key range and bounded [Store visitor](../../crates/tidefs-local-object-store/src/store.rs)
   as the singleton. Keep the general collector for transformed devices,
   nested replicas and other callers. Do not copy the singleton's rule
   that a repeated generation always conflicts: two members can carry
   identical receipts.
2. Share the Pool's existing inventory reduction. Check the key binding,
   positive epoch and generation, full equality on generation reuse,
   and `receipt_supersedes` against the previous winner for the object.
   Preserve member and key order, including across batch boundaries.
   Check the resulting maximum against the observed limit. Keep the
   preflight comparison and split-ceiling rules. Neither a per-member
   maximum nor one fast replica establishes cross-member consistency.
3. Keep the reduction private. **Within a member**, return the first
   frame-read or frame-decode error in key order. Save the first semantic
   error instead of returning it from the visitor. Stop reducing but keep
   checking the remaining frames on that member. Return the saved error
   only if those reads succeed. **Between members**, finish or fail the
   first before moving to the next. Discard all partial results on error.
   A singleton's interleaved error order does not change.

Use the inline path on small inventories or a busy worker pool. Otherwise
borrow the existing worker budget for small frames in batches of at most
256. Fall back to the exact reader at the original position on a short or
oversized read. At 1 KiB per small frame that is at most 256 KiB of small
frame input per batch, **not** a total memory bound. Charge results,
scratch, larger exact reads and the maps separately. For `r` receipts the
two ordered maps still take up to `O(r)` entries and `O(r log r)` work.
Do not multiply that state by workers, datasets or sites. If the maps
exceed recovery memory, shrinking the batch alone cannot solve it.

[`RawReceiptScanBatches.v`](../../proofs/local-root/RawReceiptScanBatches.v)
checks that the bounded traversal returns the same final state or error
as collecting one member at a time (`waves_match_pool_inventory`). It
assumes the same ordered positions and exact frame outcomes and a pure
reducer. Test a malformed receipt followed by a damaged frame on the same
member, then move the damage to the next member. The reported failure
must change. Include equal copies, conflicting generations, reversed
epochs, empty ranges and a busy worker pool.

Compare peak memory, bytes and readiness under the original clean and cut
gates. Vary inventory size independently of partition size and reverse
device presentation without changing the durable roster. The first member
was slower in both measured boots. Check whether the cost follows the
device or traversal order before changing scheduling. If bounded reads
still miss readiness, measure the cost of the repeated passes before
sharing any evidence across them.

### Read cold framing in bounded dense windows

**Trial result: keep the 16 KiB window.** The
ordinary writable singleton mount first scans for its access probe, then
scans with writable custody. Each Store scan follows physical offsets in an
admitted span. It selects and checks headers, sequence, epoch, footer and
successor framing in order. It does not establish that the selected receipt
or payload can be read; those checks remain independent and fresh.

The current 16 KiB window refills on header misses and dense frames. A
large-frame footer bypasses it and reads its exact range. A cold read-only
catalog and writable replay on one Linux raw-member fixture each issued
104,566 positioned reads. The positioned calls accounted for most of both
instrumented scan windows. Their cost includes kernel work and waits, not
just media service. A wider fixed window can prefetch large bodies that the
scan does not need, and removing only already covered footer reads leaves
most of the measured read time.

Keep one window per cold scan. Start at the current fill size, grow to at
most 64 KiB after a run of successfully checked dense frames, and reset
that choice after a wide frame or at a span change. Keep the existing dense
frame threshold independent of the window capacity. On bounded misses
that should not refill, continue exact reads. On a short or failed refill,
discard the whole speculative window and issue the original exact read.
Read within the current span; never consume bytes past its end. Online
checkpoint replay, sharing between imports, layout and durability are
unchanged. [ColdRawFramingWindow.v](../../proofs/local-root/ColdRawFramingWindow.v)
checks the stable-media slice and exact fallback for any window size. A
new I/O failure need not appear at the same instant in two different read
plans. Neither plan may consume partial speculation or turn a required
unreadable frame into accepted replay.

Compare alternating installed stock and trial builds on the same cold
carrier, through the first exact read and clean export. Use a synced
source-tree fixture marked by an owner cut and check both full readbacks.
Cover large, separated frames, span boundaries, damaged framing and exact
read errors. Count independent views, read requests and bytes; reject if
readiness does not improve repeatably or the large-frame control regresses.
No extraction or OpenZFS gain follows from improving this scan.

The paired trial widened misses from 16 to 64 KiB after eight consecutive
checked frames of at most 4 KiB. It compared two optimized builds based on
`tidefs/tidefs@61accf37` in base/trial/trial/base/base/trial order. Each
ordinary writable mount started in a fresh Linux guest from an exact clone
of the same raw carrier. The writer had synced each file and directory
before the owner was killed, then the virtual machine was killed.

| Result | Base | Trial |
| --- | ---: | ---: |
| First mount ready, seconds, all arms | 12.40, 11.75, 11.23 | 11.45, 11.52, 11.44 |
| Median time through first verified readback, seconds | 60.58 | 60.83 |
| Read requests completed by the guest block device before readiness | 4,305 | 4,240–4,244 |
| 512-byte sectors read by that device before readiness | 752,824 | 753,392–753,872 |

Both passes in all six runs matched all 34,582 paths and metadata, eight
symlink targets, and 239,782,833 bytes in 32,768 files. All six exported
cleanly. The last pair was slower to reach readiness with the wider window,
and the trial did not improve median time through the first readback. The
block counts are not positioned-read counts. This trial failed the readiness
and readback gate, so no additional large-frame timing or damaged-media
qualification accompanied it. No runtime change landed.

Paired run log SHA-256:
`98cdbb7b94a1bc2b1720211bfb0b902960b3c9349375fc9a7b8cbbe4de8ac2e6`.

### Read nearby receipts together without skipping a slot

**What can a cold open skip?** Under today's full inventory check, a
successful import must observe every required current receipt slot, even
on the second mirror member. Leave a saved maximum, selector and all other
frames unchanged and make just that slot unreadable. A reader that never
observes it makes the same decision on both images. A checksum records
what to expect, not whether the device can still supply it. This argument
does not require three scans, one I/O per slot or reading every payload.

At `07f645e19` the [Store](../../crates/tidefs-local-object-store/src/store.rs)
starts `scan_block_device_for_index` from a checkpoint when present, then
checks framing during replay. `apply_raw_receipt_selection` can still
change the index. The [framing window](../../crates/tidefs-local-object-store/src/store/raw_framing_window.rs)
may happen to cover receipt bodies. Neither a header and footer nor an
earlier birth at the same key is the required observation. Keep framing
and receipt verification separate. Start from the final selected locations.

For each direct member of the mirror, compare two schedules **inside**
the [existing ordered pass](#stream-placement-receipts-during-mirror-import):

1. Keep exact key-order reads for small or scattered inputs. Otherwise
   tag the next bounded wave by key ordinal. Sort descriptors by physical
   offset. Coalesce only checked, admissible ranges on the same held
   member. Cap both span and extra bytes across gaps. Never widen into a
   label, a mutable tail or a range outside the grant.
2. Slice each complete frame at its checked offset. Run the exact decoder
   against its own key, location, length and birth. Put the result in that
   ordinal's slot. A wider read can fail in a gap. If the device permits
   exact retries, charge and perform them for unresolved frames. A real
   frame error stays an error. If retries or speculative reads could change
   the required observations, use exact reads from the start.
3. Feed results to the Pool in original order, not completion order. Keep
   the member boundary and error priority above. Discard the wave before
   reusing its slots. No result crosses an authority change, a required
   second observation or a process restart.

For `k` slots the sort costs `O(k log k)` comparisons and the ordinal array
costs `O(k)` entries in addition to the bounded read buffers. Budget the
worst case of both grouped reads and exact retries. Choose grouping only
when saved requests pay for sorting and extra transfer. Measure distinct
blocks per wave and repeated blocks across waves. If key order spreads
neighbors over too many waves, reject grouping rather than allocating a
member-sized buffer. Measure [guest refaults and reads](../../validation/sustained-mirror-zvol/README.md#file-cache-pressure-during-mirror-import)
at both RAM sizes, not just positioned calls.

**Keep grouping off for the [measured two-writer layout](../../validation/sustained-mirror-zvol/README.md#receipt-locality-on-the-exported-mirror).**
At 256 keys, grouping can remove at most 1.6% of calls with a 16 KiB
span cap. Even a 4,096-key wave still counts 81,123 frame pages across
waves for 45,062 distinct pages. Test the compact reduction and fewer
passes first. Reconsider grouping for layouts that put nearby keys on
nearby pages, not merely for larger pools.

[ColdReceiptCoverage.v](../../proofs/local-root/ColdReceiptCoverage.v)
checks the lower bound for adaptive readers under independent slot failure.
It also proves that gathering exact stable outcomes in any order, with an
exact fallback for missing entries, preserves the member result and first
error. It assumes correct range selection and decoding. It does not show
that a provider supports reordering or that this schedule is faster.

### Verify singleton receipts in the existing read waves

Writable raw singleton FUSE import admits a read-only access probe and then
a writer on the held member. Each observation checks the current receipt
ceiling. The bounded Store workers read and verify stored frames, but the
Pool decodes the receipt, checks the replay seal, and binds it to its key in
one serial turn. Neither the saved maximum nor a receipt from the access
probe substitutes for the writer's observation.

Test moving stateless receipt verification into that same bounded wave.
Return only the checked generation or exact row error to the singleton
reducer. Keep the reducer's duplicate detection and final durable ceiling
check in the owner. Preserve frame-before-decode within a row and earlier
rows before later ones, even if a later worker finishes first. Use the same
inline checks for a small inventory, when workers are busy, and for frames
that the small reader cannot consume. Do not retain decoded receipts across
waves, increase the worker budget, or change the mirror merge or the
on-media format. Under stable held reads, the [batch model](../../proofs/local-root/RawReceiptScanBatches.v)
compares ordered reduction with the serial result. It does not prove I/O
stability, decoding, or a scheduling gain.

Compare alternating stock and candidate reopens of the same durable Linux
archive prefix on a single member. Measure cold mount readiness and time
through the first fully verified read with the same cache and CPU budget;
check a second pass and include a clean exit. Refuse an unreadable frame,
a bad receipt with valid framing, and a repeated generation in the original
order in the threaded and inline paths. Keep the serial path if readiness
does not improve across pairs, if end-to-end cold verification slows down,
or if startup cost moves into memory pressure on the bounded guest. This
can shorten reopen, not remove the ordinary close barrier that dominates
archive extraction.

The private trial did not qualify. Stock `tidefs/tidefs@f3a6b7e4` and
candidate `tidefs/tidefs@6569b00e` ran three alternating writable FUSE pairs
from one cleanly exported Linux 7.0 prefix. Each import had a private
cold copy on a raw loop member and the same four-CPU affinity. Each arm
matched all 34,582 paths, including 8 symlink targets, and all 239,782,833
file bytes in two passes before clean export. Time through the first read
includes the name, metadata, data, and inode checks.

| Pair | Ready, stock / candidate (s) | First verified read, stock / candidate (s) |
| --- | ---: | ---: |
| 1 | 7.51 / 7.70 | 51.43 / 52.61 |
| 2 | 11.26 / 7.61 | 72.38 / 53.00 |
| 3 | 9.03 / 7.53 | 53.04 / 72.22 |
| Median | 9.03 / 7.61 | 53.04 / 53.00 |

Median peak owner memory was 393,700 / 393,500 KiB. Readiness did not
improve in every pair, and moving decoding did not give a repeatable gain
through readback. The six focused tests passed, including ordering when
several rows fail. The trial did not exercise a damaged mounted member or
an owner cut. The stock path remains in use.

| Evidence | SHA-256 |
| --- | --- |
| Stock installed CLI | `7e47786a5f5ec02900169a1b09029d1c812f39d98920d8d8c4a43351ab006458` |
| Candidate installed CLI | `d2e21b70c02f016387b9be08120bc25fb28d37ec8b35d6169594c9badfdba724` |
| Archive prefix | `5bec31fbf4ee1cc4c790670f2c20bf0b41e3b1a36bae08a83f75838224a03ed2` |
| Exact byte readback digest | `db52c30ef2a563c1cfaa41fadc558573a5c43f85c3c71b5faa03ac4c709fdec6` |
| Focused tests and installed builds | `313b57cb875e040209f5f1356a2da16b09b0ddb7a7327c9b5825ab84f26283bb` |
| Mounted comparison log | `2538c5f756789d1c70e03b6f9511cc957ebc2f2bd5882ae7b11a27afca3a49a8` |

### Check a mirror ceiling without two maps of receipts

**Memory alternative for the same task.** The earlier buffer-only trial
(`72cb7fdbe`) found no useful memory saving on a small mirror. On the
[re-exported two-writer pair](../../validation/sustained-mirror-zvol/README.md#memory-at-mirror-readiness)
the owner peaked near 409 MiB. A [separate diagnostic](../../validation/sustained-mirror-zvol/README.md#live-receipt-storage-during-cold-import)
found 58.01 MiB of map entries and owned vectors live alongside 31.29 MiB
of raw candidates. Compare the streaming reducer with the compact check
below on the same images. Charge tree slack, worker scratch and allocator
overhead separately. Keep the general reducer as the error oracle.

`max_valid_placement_receipt_generation` needs the maximum without the
resulting object map. For **two direct, single-slot members** compare
the general reduction above with this alternative. Do not change callers
that need all winners, or assume this works for three or more versions.

1. Merge the two immutable index ranges by physical receipt key, retaining
   the original member and key ordinal. Verify both frames independently.
   Equal objects must bind to the same key; equal keys need not identify
   the same object. After checking binding, each object can occur at most
   once per member. For a common object, apply `receipt_supersedes` to the
   two versions here. There is no third version to compare later.
2. Emit `(generation, original rank)` for every decoded row except an
   **identical full receipt** already present on the first member. Never
   drop a row just because its generation, digest or physical key matches.
   Sort the pairs in place by generation then rank. Equal generations now
   conflict. The second rank in each run is the first offending position
   for that generation. Retain the earliest conflict and the maximum.
3. Merging changes read order. Return the earliest error by original
   member, then frame errors before semantic errors, then key ordinal.
   At one ordinal check binding and decoding before generation conflict,
   then epoch order. Compare against the ceiling only after success.
   Neither stream may publish partial results. Use the ordered reader
   instead if immutable input or out-of-order inspection is not assured.

The [compact path is already installed](../../validation/sustained-mirror-zvol/README.md#mixed-cold-readiness-on-signed-887aa49cd),
but its paired walk still reads one frame at a time. Try the Store's
bounded exact-read workers for one wave of merged keys at a time. Keep
key order for reduction and retain each member's original error rank.
Do not group adjacent disk ranges, keep evidence between opens, or
change the general inventory reader. Under host worker pressure and
for small inventories, keep the inline exact reads. The worker scratch
must remain bounded independently of member size and the generation
range. Reject the wave path if it changes the first refusal or moves
work into mount readiness, first I/O or rollback without a repeatable
improvement through verified cold access.

Count `R` indexed slots across both members before allocating. Reserve
the peak through writable open before label activation. Recheck counts on
each pass. Two checked 64-bit fields need at most `16R` bytes of pair
storage (2,362,304 bytes for 73,822 slots on each member). Charge actual
capacity plus both read windows and sort scratch. If this fits, one pass
over the frames and `O(R log R)` comparisons suffice. Do not allocate a
bitmap up to the largest reserved generation.

If only `K` pairs fit, a bounded fallback can sort the next `K` emitted
pairs, check internal runs, then binary-search the rest of the stream
against that window. For a match, take the later of the incoming rank and
the window's **least** rank for that generation. Keep the earliest such
error across all windows. Repeat from the next window on the same pinned
input. This compares every conflicting group, even across a window boundary.
Budget up to `ceil(R/K)` passes; do not allow unbounded rereads or mix
observations after a failed read or authority change. If no pair fits or
the pass budget fails, use another funded exact path or refuse for lack
of resources before mutation. Never discard a generation to make room.
An ordinary supported import hitting that refusal fails acceptance.

[`compact_mirror_ceiling`](../../proofs/local-root/SingleSlotReceiptCeiling.v)
proves that after exact duplicate removal, generation uniqueness is
equivalent to checking full receipt equality on generation reuse. It
assumes a complete first-member lookup and distinct slots within each
member. It does not prove the merge, error ranking, memory use or Rust.
Compare those against the existing reducer, including colliding keys,
unequal copies, missing rows, a conflict straddling a window and a frame
failure after an earlier semantic error. Reject a smaller allocation that
loses the gain to extra reads or delays first verified access.

#### First implementation: one sorted array on the selected pair

On two direct single-slot Store members, keep their current index guards
for this check and merge the two receipt-key ranges. Read each present
location with the existing Store decoder. Two copies of the same object
meet at the same key; copies of different objects can also share a key.
Only full receipt equality suppresses a duplicate generation row. Check
epoch order only for copies of the same object.

Reserve one fallible array of `(generation, original rank)` pairs before
reading frames. If the bound cannot be reserved, keep the general reader;
do not start a partial compact check. The compact path owns only the two
current receipts besides the rank array. The rank ordering puts the first
member before the second, frame errors before semantic errors on that
member, and binding/decode before generation before epoch at one row.
Return the earliest such error, even if the merge found another first.
With no error, use the same validated maximum and the same ceiling check.
This does not retain evidence across opens or change the durable format.

[`MirrorReceiptErrorOrder.v`](../../proofs/local-root/MirrorReceiptErrorOrder.v)
checks the error order and the equivalence of selecting its minimum under
reordering. It assumes the same required slots and exact frame outcomes;
it does not prove the Store read, rank array or cross-member merge. Check
those against the general reader and the installed matched cold-open path.
Keep the sorted array as the control before trying dense indexing.

#### Avoid sorting a dense generation range

For the [two-member check](#check-a-mirror-ceiling-without-two-maps-of-receipts)
only, try direct indexing when the admitted receipt limit `D` is positive
and at most the combined slot count `R`. Use the old limit on an interrupted
reservation. On a sparse or unknown range, start with the pair sort. Never
size a table from a receipt read off disk. Reserve the **same** `R` pairs
and sort scratch before choosing the direct path. It saves comparisons
on dense inputs, not worst-case memory.

After exact duplicate removal, number rows by their **original** position
starting at one, keeping gaps. Track the maximum separately. For generation
`g` in `1..D`, store the least rank seen in slot `g−1`, with zero for empty.
On a repeat at rank `r` with saved rank `p`, offer `max(p,r)` as a conflict
and keep `min(p,r)` in the slot. Keep the earliest conflict across all
offers. If one generation arrives at ranks 9, 2, 5, its first conflict in
member order is 5, neither 2 nor 9. A seen bit cannot recover that rank.

Pack two `u64` slots in each reserved pair. Initialize only the first
`ceil(D/2)` pairs. On the first `g > D`, **do not return a ceiling error**.
Expand the initialized length to `D` pairs. Walk slots backwards, writing
each occupied rank to pair `g−1` as `(g, rank)` and marking empty pairs.
Read a slot before writing its pair. The write cannot touch lower slots.
Compact occupied pairs forwards. Append the triggering row and the remaining
representatives, then sort once. Take the least original conflict rank
across the saved conflict and all sorted runs. Still apply the full error
order above. This switch needs no reread: each retained pair replaces at
least one input row. Check sizes and rank arithmetic before admission.

The [measured mirror](../../validation/sustained-mirror-zvol/README.md#generation-density-on-the-exported-mirror)
would initialize 786,752 bytes and take `O(D + R)` work without switching.
The switch costs `O(D + R log R)` in the worst case. Compare against just
sorting: initialization and scattered updates can cost more than they save.
Keep the simpler sort unless the switch improves verified cold access.

In [SingleSlotReceiptCeiling.v](../../proofs/local-root/SingleSlotReceiptCeiling.v),
`ConflictRank.first_conflict` checks generation uniqueness at every original
rank cut. `switch_to_sort` preserves it when compaction emits exactly one
minimum per occupied slot and sorting preserves the remaining rows. Neither
proves packed writes, I/O order or precedence over other errors.

### Stop rewriting idle dataset names on sync

On the installed `67ef41f22` build, adding 240 bytes to each of 32 idle
volume names added **15,360 bytes** across the two copies of the Pool root
on each 4 KiB file or volume sync. The number of datasets never changed.
[PoolRuntime](../../crates/tidefs-pool-runtime/src/lib.rs) calls
`root.catalog.encode()` in `encode_pool_root`. The [catalog encoder](../../crates/tidefs-dataset-catalog/src/lib.rs)
collects all entries and writes every path. A faster ID lookup or a cached
encoding still leaves those bytes in every new root.

**Installed comparison.** Use six fresh two-copy Pools on Linux, each with
two 128 MiB file members. Import the root with FUSE. Create 33 local-sync
volumes of 8 MiB each, first `source`, then `idle0000`
through `idle0031` plus 0, 128 or 240 `x` bytes each. Attach `source`
through ublk at queue depth eight. Alternate nine writes to a new root
file with nine to the volume. Advance each offset from zero by 4 KiB and
sync each distinct 4 KiB page before issuing the next write. Run the three
sizes file first, then in reverse size order volume first.

| Idle name bytes each | Catalog bytes | Pool root bytes per member after the first file sync | Extra root bytes per sync across both members vs. 8-byte names |
| ---: | ---: | ---: | ---: |
| 8 | 2,682 | 6,151 | 0 |
| 136 | 6,778 | 10,247 | 8,192 |
| 248 | 10,362 | 13,831 | 15,360 |

Inspect the framed [Pool roots](../../crates/tidefs-pool-runtime/src/pool_root_wire.rs)
**after export**. An earlier diagnostic stopped when two separate live
scans disagreed. They were not a consistent observation. In the six clean
runs generation 34 held all 34 entries. Generations 35–52 on both members
each changed just one typed row, in the issued order. When the volume
wrote first, its first sync produced a Pool root 52 bytes shorter than
the table shows. All 216 new root payloads contained their Pool's unchanged
catalog. Fresh imports verified all 33 volume names and IDs, file bytes
and the full `source` volume including its zero tail. After the second
export the images held the measured records and one or two more roots
without a typed row change. Exclude these from the sync
counts. The table measures encoded payloads, not device traffic, latency
or recovery from power loss.

**Switch on bytes and edit mix.** Keep small catalogs inline while they fit
and a separate page would cost more. For the [paged design](bounded-metadata-publication.md#publish-the-changed-paths),
keep the ordered name index behind an authenticated reference. A data-only
commit should reuse that reference and update just the affected ID paths.
Keep large name values out of the hot ID leaves too. Check the [two indexes](bounded-metadata-publication.md#check-the-catalog-without-joining-it-all-again)
under the same selected parent. Never let a cached name page supply the
policy for a different dataset incarnation.

#### Count shared pages once per publication

Consider a two-level tree with no split or merge. Publishing edits to two
different leaves together writes three pages. Publishing one generation
per sync writes four: each generation has its own parent. Summing both
paths overprices the first case. Taking their union across a measurement
window underprices the second. Preserve the actual publication boundaries
when comparing inline and paged costs. Do not infer them from sync counts.

For each tree in one proposed successor, use the [ordered cursor](bounded-metadata-publication.md#publish-the-changed-paths):

1. Plan splits and redistribution first. Use the **output** key intervals.
   Visit every changed leaf in order, including siblings rebuilt without
   a caller edit. Carry one key per visited leaf and its path of dirty
   pages. Charge removals, empty trees and any output outside those paths
   separately. Discard the count if the parent or plan changes.
2. Walk the path from leaf to root. Charge a page when the next key is
   at or beyond its exclusive upper bound. On the final path charge all
   remaining pages. Use the page's actual encoded length and protection
   on each target. Start afresh for each index and publication. A worker
   boundary is not the end of the stream: pass the next key across it or
   merge the ordered runs before counting.
3. Check the order and ranges before using the quote. For keys 0 and 1
   in separate leaves, processing 1 then 0 skips the leaf for key 1
   because 0 is below its upper bound. Sort unordered edits within the work
   budget, preserving same-key order. If exact coverage is unknown, keep
   the legal incumbent or reserve a checked worst case for a required
   change. Reject invalid tree structure.

For `k` ordered paths of height at most `h`, allow `O(k × h)` boundary
comparisons and `O(h)` cursor slots. No set of all changed pages is
needed. [PathCost.emit_exact](../../proofs/local-root/CatalogDelta.v)
proves that this emits the same pages as keeping the last occurrence of
each page across the paths. It assumes each path visits a page exactly
once if its interval covers that key and never otherwise. It does not
prove the planner found every changed page. An independent check matched
a set per publication in all 450,036 cases: zero to four visits over five
keys, every split into publications and 81 three-level layouts. Each gap
separated leaves, separated parents too, or stayed in the same leaf.

Include placement receipts, [conversion](#switch-without-splitting-authority)
and retirement in the comparison. Charge aborted attempts separately.
Use the [shared switching rule](#control-the-total-cost-not-one-counter):
fewer root bytes alone cannot justify a change. If the next edit cannot
fit, fund the split before admission or refuse the edit.
Repeat with short names, large properties, renames and concurrent policy
changes. Reject a paged plan that still rewrites the idle names on data
sync or moves the same work to a full scan on each read. Compare both
carriers through export and first verified access under limited RAM.

### Check ancestry without copying the catalog per edge

At `0c2830283`, [PoolRuntime::open](../../crates/tidefs-pool-runtime/src/lib.rs)
already checks the typed roots against a sorted list of dataset IDs and
kinds. It discards that list. The next three checks still copy every
catalog row to follow a single parent or look up a known ID.
[DatasetCatalog](../../crates/tidefs-dataset-catalog/src/lib.rs) calls
[`entries()`](../../crates/tidefs-btree/src/lib.rs) before searching, so
even a match at the first key copies the last entry's properties.

**Cold mirror diagnostic.** Start with the [mixed seed](../../validation/power-cut/mixed-mirror):
the root filesystem, a volume, a snapshot of each and a clone of the
volume snapshot. Add unmounted filesystems, snapshots of that volume or
more clones of the same snapshot. Export each fresh pair of 128 MiB
members. Boot two clean Linux `7.0.0-44-generic` guests per pair on separate
byte-identical copies, one with the installed default CLI and one with
only the import owner instrumented. In all twelve reopens the FUSE file
(4 KiB) and the first 128 KiB of both ublk devices matched the seed.
Both attachments drained and the owner exported cleanly.

| Extra filesystems / snapshots / clones | Rows | Lineage | Snapshots | Clones | Copies across both opens |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 / 0 / 0 | 5 | 20 | 15 | 25 | 120 |
| 24 / 0 / 0 | 29 | 116 | 87 | 145 | 696 |
| 0 / 24 / 0 | 29 | 812 | 783 | 145 | 3,480 |
| 0 / 0 / 24 | 29 | 1,508 | 87 | 2,929 | 9,048 |
| 8 / 8 / 8 | 29 | 812 | 319 | 1,073 | 4,408 |
| 16 / 16 / 16 | 53 | 2,756 | 1,007 | 3,657 | 14,840 |

The middle three counts are rows copied **per runtime open** in the
diagnostic owner. Each import ran the checks twice with identical counts.
Sum `entries().len()` separately at the published-lineage walk, its
parent search, `list_all` and `get_by_id`, resetting at each phase.
For `N` entries, `L` parent steps across published chains, `S` snapshots
and `C` unpromoted volume clones, the three phases copied `N(1+L)`,
`N(1+S)` and `N(1+4C)` rows respectively. The four lookups are the clone,
its snapshot, the source volume and the clone again at volume open.
These are logical row copies at those sites, not total allocation, disk
reads or elapsed time. The 18-console manifest (six seeds plus reopens)
has SHA-256 `8ea147f0b7bc05876bb62ba8ac002d0407cfbb8754b5f2d82745551f13965db0`.

**Implementation target.** Keep one checked view for this open, not a
second catalog. The catalog owns path and parent resolution. The runtime
owns typed roots, immutable reads and the decision to expose a carrier.

1. If the caller has the path, borrow the exact entry from the existing
   path tree. Check its ID against the reference before using the kind,
   flags or parent. Walk entries in path order without `list_all` copies.
   Keep that order for error reporting. Do not copy property blobs.
2. For ID-only edges, extend the temporary `CatalogRootJoin` on open.
   Sort full IDs once with borrowed row and path references. Keep the
   compact kind-only check for publications that have no ancestry work.
   Reject duplicate IDs before lookup. Use binary search for each parent,
   or a linear search within one small inline array if it wins on the
   target. Never allocate a new array per edge. An isolated path lookup
   should not build this index. Drop it before changing the catalog.
3. Keep the published chain's exact hash input: own ID, then successive
   parent IDs in order. A cached parent digest cannot replace those bytes.
   Check snapshot base paths at every edge. Preserve duplicate-edge and
   cycle errors separately. For long chains use a walk number per sorted
   slot instead of searching the entire visited prefix at every step.
   Clear marks before reusing a number. Sharing a parent across two walks
   is legal. Verify the selected snapshots and clones against their own
   immutable references, not today's source data.

[CatalogRootJoin.v](../../proofs/local-root/CatalogRootJoin.v) checks
the change to each ancestry walk. With unique IDs, a permutation of the
same rows and a fresh walk number, `Ancestry.fresh_walk` preserves the
ordered hash input and the first error under the same path check. Start
with no marked parent, even though the hash already includes the child's
ID. Check the immediately preceding parent before testing for a cycle.
`Ancestry.enough_steps` bounds one walk by `N + 1` inspections, including
the final stop or error. For a self-link the first step follows the ID
and the next detects the repeated edge. Check the addition for overflow.
The model specifies lookup by its result. The implementation must still
verify the search, slot lifetime, path predicate and order across walks.

For the sorted plan budget `O(N)` temporary slots, `O(N log N)` setup
and `O((L + S + C) log N)` ID lookup work. Count path bytes compared,
chain bytes hashed and immutable reads separately. Deep chains can still
make `L` quadratic. Size the slots and marks against import memory before
allocation. If only the existing compact join fits, permit a borrowed
scan only within a checked work limit; otherwise report resource exhaustion
before activation. Do not skip verification. For a paged catalog, group
ID requests by authenticated page under one selected root, not one remote
round trip per link. No per-carrier or per-node copy of the authority.

Repeat the six shapes with deep lineage and large unrelated properties.
Compare peak memory, copied bytes and time through first verified file
and volume reads with the unmodified build and matched OpenZFS mirror.
Reject a plan that still copies the catalog per edge, loses the small
case to index setup or accepts a renamed source with the wrong identity.
Check [reuse across opens](#reuse-verification-within-one-import) separately:
removing one open alone leaves the same growth in the other.

### Reuse verification within one import

**Proposal.** Keep the read-only access check. Avoid repeating a pure
check of the same immutable input under the same import claim. Never
reuse the decision to grant write access.

At `1fcd0f3c5` the [mount daemon](../../apps/tidefs-posix-filesystem-adapter-daemon/src/lib.rs)
asks `PoolDatasetOwner` to probe `access.readonly` before activating
writer labels. Both the [probe and the actual open](../../crates/tidefs-local-filesystem/src/lib.rs)
build a [Pool runtime](../../crates/tidefs-pool-runtime/src/lib.rs).
`PoolRuntime::open` loads typed roots and checks lineage, snapshots and
clones. Writable open can also finish a selection or resume reclaim.
The [interrupted import trace](../../validation/sustained-mirror-zvol/README.md#where-the-interrupted-import-spent-its-time)
shows repeated reads on both members. It does not say which calls caused
them. Count reads and CPU by phase before choosing what to retain.

1. **Keep one claim.** The [import owner](../../crates/tidefs-pool-import/src/lib.rs)
   must retain the exact admitted member handles and exclude other writers
   from selection through recovery. No pathname reopen can establish that
   continuity. Start with a complete local roster and an unambiguous
   selection. Keep the existing separate recovery for pending removal,
   repair, missing members and uncertain selection. Do not pass retained
   results to a successor owner or across a site handoff.
2. **Separate evidence from effects.** Let the store retain verified
   immutable pages and the runtime retain their decoded facts, charged
   once. Identify a check by the claim, member and topology, selected
   receipt and root, object birth, expected digest, format, authentication
   context and validation rule. A filesystem dataset check also needs the
   dataset ID and any inherited property sources. A mirror check depends
   on every required copy. FUSE and ublk supply no alternative check.
3. **Run the actual open's checks in order.** The probe grants no replay,
   repair, reclaim or label writes. Resolve access before activation and
   recheck the selected dataset and effective access before service. Keep
   fresh checks of mutable labels, selectors, liveness and every required
   media readback, including `finish_canonical_root_open` in the
   [store](../../crates/tidefs-local-object-store/src/pool/mod.rs). A
   successful decode of retained bytes cannot prove that a device still
   serves them. On changed authority stop admission. On a missing or
   evicted fact run the ordinary check. Propagate its error.
4. **Invalidate before effects.** Drop all checks that depend on a range
   before submitting a write to it, including label activation. Include
   indirect inputs such as a parent mapping. Unknown overlap drops all
   affected evidence. A failed write is not evidence that the old bytes
   survived. A lost claim or crash discards the entire in-memory set.

For `n` retained checks with `e` dependencies, a full invalidation scan
takes `O(n + e)` work. Index by member and interval only when measured
scans cost more than maintaining the index. On small hosts reserve recovery
scratch first and permit zero retention. On large pools prefer the checks
that save the most work per retained byte. Never pin a partition-sized image.
If the dominant cost is the first scan, redesign the selected index or
replay bound instead of enlarging the cache.

[`MountedProbeReuse.v`](../../proofs/local-root/MountedProbeReuse.v) checks
that a traversal whose next check depends on the previous answer returns
the same result as fresh validation with no more *fresh-check* work. This
assumes complete dependencies and invalidation, including loss of an input.
`missed_peer_change` shows why a primary alone cannot justify a mirror hit.
The proof excludes lookup, invalidation and memory costs. It neither proves
the implementation meets those premises nor changes [removal authority](../../proofs/local-root/MountedRemovalAccess.v).

Compare retention off and on with identical clean and interrupted inputs.
Change a selector, replace one member at the same path, lose a peer, change
an inherited access property and fail the second label write. Require the
same refusal, recovery and first verified data as fresh validation. Reject
the change if either mount misses readiness, if checks move into first I/O
or export, or if the [matched workload](../../validation/sustained-mirror-zvol/README.md#file-and-volume-on-one-mirror)
shows no repeatable end-to-end gain.

#### Hand off the two preflight Stores together

**Proposed first boundary.** Leave the access probe and label activation
alone. At `32a0cd1a4` the [Pool](../../crates/tidefs-local-object-store/src/pool/mod.rs)
already avoids a second writable scan on an admitted plain singleton.
For a held raw mirror, `open_single_device_preflight_existing` duplicates
each admitted file handle. The Pool checks both Stores, the reservation
markers and the placement inventory, drops the Stores and repeats those
checks on the original handles. It rejects a changed ceiling. Do not just
extend the singleton exception: the mirror can have a split reservation.

On the [re-exported pair](../../validation/sustained-mirror-zvol/README.md#three-receipt-scans-dominate-owner-open),
the second writable build and receipt check took `1.573 + 4.153` seconds
out of 18.814. That is work to investigate, not predicted savings. Removing
one build still leaves the first build's peak memory and the separate probe.

1. Try only a complete, unlocked, untransformed two-copy raw pair under
   one uninterrupted local import claim. Keep the current paths for other
   modes, path opens, pending membership changes and recovery in progress.
   Construct the pair once in private, without write authority. Preserve
   the original member order and the full preflight, including errors.
2. Move the verified state, not just a successful return code. In
   [Store replay](../../crates/tidefs-local-object-store/src/store.rs),
   `open_block_device_file` builds the selected index, history, omissions,
   retired births, append position, sequence bounds, reclaim queues and
   snapshot pins. Keep them together with the handles. Separate writable
   options from this state: preflight disables torn-tail repair. Do not
   flip a read-only flag on a Store that can still have other users.
3. Before consuming the pair, account for every input on **both** members.
   Include capacity, format identity, spans, selected receipt locations,
   the end of the scanned log and every input used to reconstruct state.
   Keep fresh selector and marker reads. Rereading a marker through an old
   index cannot discover an appended successor. Treat an unproved range
   as needing fresh validation. Exclusive custody excludes a competing
   writer, not a new media error. If the required second read can fail
   independently, retain it. On incomplete coverage use ordinary writable
   replay. Never retry away an observed error or a change of authority.
4. Hand off only a uniform, unchanged reservation. For an interrupted
   reservation keep the original two-pass comparison and lower receipt
   limit. Check deletion authority before completing the missing marker.
   Leave mutation guards, canonical root recovery, access recheck and
   service admission with the existing owner. Drop both private Stores
   before a fallback rebuild. Never keep two full pairs to compare them.

[`Handoff.coverage_exact`](../../proofs/local-root/MountedProbeReuse.v)
checks when the complete replay inputs must agree: each required input is
stable or freshly compared, assuming independent changes elsewhere. One
uncovered input can turn unreadable without changing either marker.
`same_continuation` assumes the same replay and subsequent checks. Neither
theorem establishes media stability or that Rust captures all dependencies.
If the platform cannot establish them cheaply, keep both passes and reduce
per-pass memory. Do not add a persistent trust bit or a cross-host cache.

## Demonstrate an advantage

The intended savings are fewer verified bytes per small read, fewer copied
bytes per transfer, fewer changed pages per edit, fewer barriers per group,
and no work proportional to idle datasets or uninvolved sites on ordinary
I/O. Attribute each saving to an actual call path. Reject an optimization
that just moves the work to close, recovery, repair or another dataset.

Use the [performance gate](../TEST_SIGNAL_POLICY.md#performance-acceptance)
on the exact installed revision. First beat the previous path. Then compare
with OpenZFS at equal durability. Call a result **better** only for a named
workload and configuration when throughput or p95 improves beyond measured
noise, the other meets the gate, and the gain survives full drain and cold
verification without exceeding the resource limits. Report ties as ties.
Use a matched distributed reference for a distributed guarantee. A local
zvol timing cannot establish a multi-site win.

Run the same connected workloads with three resource profiles. Start small
and grow one dimension at a time, then mix them. Keep input, service caps,
cut locations and limits fixed between competing implementations.

| Profile | Vary | Reject the design if |
| --- | --- | --- |
| Raspberry Pi class, one local device, bounded RAM and cores | Cold empty trees to wide directories, sparse high offsets, memory pressure during sync, restart with cold cache | Metadata or scratch grows with address space, recovery needs the warm cache, or optional work prevents a sync. A capped VM is a budget test, not ARM hardware evidence. |
| Large host with many queues and devices | One then many active datasets, uniform then one hot range, simultaneous barriers and refill under rebuild | Unrelated work waits on the held operation without a shared dependency, contention moves to a global counter, or debt grows past its limit. |
| Multiple sites | Unequal capacities, slow links, concentrated writes, site loss during handoff, rejoin and repair under foreground load | Ordinary work fans out with uninvolved nodes, old and new writers can both commit, a site promise rests on one site's metadata, or rebuild starves foreground progress. Simulated sites do not prove physical isolation. |

### Compare file and volume sync on the same mirror

The TideFS [guest cut](../../validation/power-cut/README.md#cut-before-readback-with-two-writers-on-one-mirror)
and [clean export](../../validation/power-cut/README.md#time-two-writers-through-clean-export)
now exercise competing writers. Use the [matched clean comparison](../../validation/sustained-mirror-zvol/README.md#file-and-volume-on-one-mirror)
to test both writers on identical media. The clean run cannot establish
recovery from a guest cut.
A shared publisher can improve block throughput by making a file sync
wait. The sequential reuse control and the [standalone zvol comparison](../../validation/sustained-mirror-zvol/README.md)
cannot detect that tradeoff.

Keep both controls. Reuse the zvol fixture's matched guests, fresh mirror
geometry and alternating trials. On TideFS mount FUSE and attach the named
volume through that owner. On OpenZFS mount a filesystem and expose a zvol
from the **same** mirror. Use identical logical sizes, guards, saved views,
cache starting conditions and sync calls. Do not compare the 16 MiB reuse
images with the larger zvol fixture. If one side needs larger members,
resize both, reseed and check whether either actually reaches reuse.

**Run the same trace twice on fresh media, with different endings.**
Start two clients together, each with at most one outstanding operation.
Give each its own aligned buffers. The current consumer's `expected` and
`got` arrays are process globals and cannot be shared by concurrent fills.
Split the [mixed consumer's](../../validation/power-cut/mixed-consumer.c)
short trace by descriptor. Preserve each stream's order and contents:

- 12,288 direct 4 KiB volume overwrites around 32 pages. After overwrite
  8,192, also allocate page 48 and check that the clone still reads zero.
- 1,536 buffered 4 KiB writes to file page zero.

Use `pwrite` then `fsync` for **each** operation on both streams, including
the extra allocation. Keep the original descriptors open. Never wait for
eight volume replies before issuing the next file write.

Record both start and finish times, operation counts and overlapping work.
Report each stream's operations per second from the common start through
its last sync and its own p95 from write start through sync return. Report
the joint elapsed time to the last reply. Include the extra volume operation
in the count: 12,289 volume samples, 1,536 file samples. If a quarter of
file syncs stall, they affect less than 3% of all samples. A pooled p95
could miss every one. No overlap means no evidence about interference.

| Ending | What the consumer and host do | What this tells us |
| --- | --- | --- |
| Guest cut | Signal the host on the last successful sync, **before** final readback, timing output, close or export. Hold all descriptors until the host kills the guest. | Recovery after acknowledged writes, without allowing the final checks in the existing loop to drain writes first. Record the marker-to-kill delay. This is not a physical power cut. |
| Clean drain | Keep the samples in memory. Time close, detach, unmount and export through confirmed completion. Report both the drain interval and all 13,825 operations divided by elapsed time from start through export. | Whether the gain survives normal shutdown. Charge any deferred work that still runs on import separately. Do not infer this cost from a killed guest. |

Cold-open both endings. Verify the last value of every hot page, page 48,
the guard ranges, clone and saved file. Verify rollback only after checking
the live volume. Time import through first verified access separately from
guest boot. Reject short I/O, missing completions, mismatches and timeouts;
do not drop failed trials. Apply the performance gate to each stream in
the clean run. Keep an improvement only if the other stream still meets
the gate and the work has not moved to drain or reopen. This comparison
does not replace the source-tree, standalone volume or timed xfstests runs.

#### How much can two serial writers share?

**Price the volume path alone first.** In the [signed mixed comparison](../../validation/sustained-mirror-zvol/README.md#fresh-mixed-recovery-on-signed-2001ca6ca),
the volume writer spent at least 64.108 s inside `fsync` **after the last
file reply** in every TideFS run. The OpenZFS median of 360.199 volume
writes/s gives 34.117 s for all 12,289 volume writes and syncs. Even at
95% of that rate the whole run gets only 35.913 s. The [gate](../TEST_SIGNAL_POLICY.md#performance-acceptance)
does not grant that margin automatically. A plan that leaves those calls
unchanged and on the serial path fails even if all other work is free.
If the boundary moves, count work on both sides. A shorter tail can just
mean a slower file writer.

Each client waits for its own reply. If each write needs a decision, at
most 1,536 decisions can cover both writers. At least 10,753 volume
writes cannot share with a file write. Even free pairs leave only 3.173 ms
on average for each of those unpaired writes at the reference rate. This
is a budget, not a measured cost per device flush.

**Check a proposed schedule before building a queue.** Consider one
publisher with no idle time. Both writers start together and resubmit
immediately. A file-only, volume-only or joint decision takes a fixed
`a`, `b` or `c` respectively, through reply. No two decisions overlap.
The volume finishes last or ties. Allow at most one file-only decision
to pass a waiting volume request. A pair after that decision covers the
**next** file write. Waiting counts towards the request's latency.

Use the [consumer's nearest-rank p95](../../validation/power-cut/mixed-consumer.c).
At most 76 file and 614 volume samples can exceed their respective
limits `Lf` and `Lv`. Suppose `a,c <= Lf`, `b <= Lv`, `b <= c` and
`a+b > Lv`. For `p` pairs, `s = 1536-p` file-only decisions and `n = 12289`
volume replies, some order meets both rates and both p95 limits exactly
when all these tests pass:

```text
0 <= p <= min(1536, n)
s*a + p*c           <= file deadline
s*a + p*c + (n-p)*b <= min(volume deadline, export deadline - drain)
s <= 614
if c > Lv: p <= 614
```

The last two limits follow because every bypass delays a distinct volume
reply, and a slow pair also misses even without a bypass. Do not add
the counts: one reply can suffer both. A passing split has `p >= s`.
Run `s` file-only decisions each followed immediately by a pair, then
`p-s` pairs, then `n-p` volume-only decisions. No file write waits behind
a solo volume write. [SerialPair.exact](../../proofs/local-root/MixedMirrorTail.v)
proves necessity and constructs this order when the file count is at
least twice the volume miss allowance. With fixed prices each test is
linear in `p`: intersect the integer bounds in constant space and time.
Check zero slopes, rounding, overflow and whether drain alone exceeds
the export budget before subtracting.

**Example, not TideFS timings.** Use the published OpenZFS medians above
as separate targets, without noise. Round down the file, volume and export
budgets to 4,442,092, 34,117,251 and 34,239,026 µs. Allow 114,000 µs drain
and use `Lf=3338`, `Lv=3175` µs. Set `a=2200`, `b=2630`, `c=3100` µs.
Timing alone permits 915–1,180 pairs. Volume p95 raises the minimum to
922. Pairing every file write takes 4.762 s for the file alone. Raising
`b` to 2672 µs leaves no feasible count. Raising only `c` to 3176 µs
still permits 957–1,089 pairs by throughput, but none by p95.

Even the right count can hide interference. With the original prices,
execute 512 file-only decisions, 1,024 pairs and 11,265 solo volume
decisions. Both orders below finish the volume in 33.928 s with 3.100 ms
volume p95. Finish each order with the remaining solo volume decisions.

| First 512 repetitions | Then | File finish | File p95 |
| --- | --- | ---: | ---: |
| File, pair | 512 pairs | 4.301 s | 3.100 ms |
| File, volume | 1,024 pairs | 5.647 s | 4.830 ms |

**Implementation test.** On the [shared sync path](transaction-writeback.md#find-the-work-required-by-one-sync),
record which replies each durable decision covered and how long each
writer was already waiting. Count a pair only with evidence for both
requests. Compare solo dispatch with joining compatible ready work under
the same age and bypass limits. Never wait for a future request to force
the example order. Keep the oldest request's funded path. If its partner
is late, incompatible or over budget, use that path before any joint
effects. Fence uncertain selection as usual.

Measure the actual cost distribution, including page 48, folds, handoffs
and drain. Do not substitute means into the fixed-price proof to predict
p95. The real consumer has dispatch gaps, and preparation may overlap.
Use per-writer samples and the untraced [matched comparison](../../validation/sustained-mirror-zvol/README.md#file-and-volume-on-one-mirror)
for acceptance. If solo service still exhausts the budget, change the
[durability path](transaction-writeback.md#make-one-mirrored-overwrite-durable-without-a-root-per-sync)
before tuning the pairing policy. Do not extend this two-writer schedule
into a global queue across independent datasets or sites.

#### How long can a foreground fold stop both writers?

**Count from the offer, not just syscall entry.** In the [paced mirror
check](../../validation/sustained-mirror-zvol/README.md#same-guest-loop-device-check),
OpenZFS missed no 10 ms file deadlines. At 896.491 joint writes/s,
13,825 writes through export took about 15.421 s. The last of 1,536 file
offers was due at 15.350 s. That leaves **about 71 ms** for the last
file sync, any remaining volume work and export together. The [TideFS
repeat](../../validation/sustained-mirror-zvol/README.md#repeat-on-a-newer-block-enabled-build)
at `e041b4e02` missed 1,535 deadlines and still had 11,291 volume replies
over 47.355 s after the last file reply. Even an on-time file writer
would lose with that tail. These loop-device diagnostics set a scale,
not an acceptance threshold or an attribution to folding.

Before choosing how many [selected overwrites](transaction-writeback.md#make-one-mirrored-overwrite-durable-without-a-root-per-sync)
to fold into a checkpoint, test the pause as well as the average cost.
Consider one serial publisher. Each cycle starts with a full prefix.
Folding it blocks the first file operation for `h` slots, then `k` file
writes refill the prefix. Each write and sync costs `a` slots, offered
every `P >= a` slots. Serve the file as soon as possible. Each spare
whole slot can finish one independent, ready volume write and sync.
No pairing, gaps, or overlap. Start and end with the same fold obligation.

Let `s = P - a`. For file reply `j` (from 1) in a cycle starting on time,
lateness past its deadline is `max(0, h - j*s)`. A tie is on time.
With `r > 0` complete cycles, at most `m` late replies and `v` required
volume completions by the end of the last period, check all three:

```text
h <= k*s                                           catch up each cycle
k <= floor(m/r) or h <= (1 + floor(m/r))*s         meet the miss limit
v + r*h <= r*k*s                                   leave room for volume work
```

[PacedFold.fits](../../proofs/local-root/MixedMirrorTail.v) proves these
conditions necessary and sufficient for this schedule with no time debt
at the end. Failing the first adds `h - k*s` slots of delay per cycle
even with no volume traffic. The last test counts capacity through
`r*k*P`, not through the last file reply. Measure the actual tail from
that reply separately. These tests do not bound an individual volume wait.

**Example, not storage timings.** Take 1 ms slots, `P=10`, 1,536 offers
and `v=12289`, including the extra allocation at page 48. A 10 ms file
p95 permits 76 misses. Matching the observed zero misses requires `h <= s`.

| File cost `a` | Prefix `k` | Pause `h` | File syscall p95 | File offer p95 | Late | Volume slots by 15.360 s |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 32 | 18 | 1 ms | 10 ms | 48 | 12,960 |
| 1 | 32 | 19 | 1 ms | 11 ms | 96 | 12,912 |
| 1 | 16 | 9 | 10 ms | 10 ms | 0 | 12,960 |
| 2 | 32 | 8 | 2 ms | 2 ms | 0 | 11,904 |

Halving both the first row's prefix and pause clears all misses at the
same total fold cost, despite a worse syscall p95. The last row leaves
385 volume writes, at least 385 ms here, before export can start.
The file columns matched the Linux [consumer](../../validation/power-cut/mixed-consumer.c)
and [parser](../../validation/sustained-mirror-zvol/run.py) at `9e29da402`.
To reproduce, drive `churn_file` with a simulated clock, advance to each
absolute wake if early, make `pwrite` instantaneous and advance `fsync`
by `a` plus `h` on zero-based indices divisible by `k`. This checks
deadline and percentile accounting only. The volume column is arithmetic.

**Implementation test.** In the Pool publisher compare the largest funded
prefix with earlier cuts on the same overwrite stream. Price each cut
separately: fixed barriers can make two half folds cost more than one
full fold. With fixed costs, test each size in constant space and time.
Compare total cost only among sizes that pass all three checks. On a
small host keep only the current and next candidate's counters. On a
wide host charge the time a fold actually blocks a shared resource,
not the sum of parallel member or site times. Do not assume a remote
quorum or page 48 fits an ordinary slot. Use the actual ordered reply
samples for variable costs, not the table or a mean service time.

If no funded size fits, change which work blocks publication. Try
preparing a frozen prefix while writes continue against the verified
suffix, charging both until the new selection and old pins settle.
Keep the funded synchronous fold if preparation falls behind; throttle
before exhausting recovery credit. Never extend replay or weaken dataset
protection to meet a latency estimate. Compare both streams at equal
debt, including drain, cold access and a cut across the fold. Keep the
unpaced [performance gate](../TEST_SIGNAL_POLICY.md#performance-acceptance).
