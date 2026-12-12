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
   filesystem authority. Require a consistent cut for Pool export, shared
   snapshots and device removal. Forbid a split if it would make an existing
   required operation impossible. Never approximate atomicity by a sequence
   of independent successes.

This changes recovery and allocation authority. It is not a switch to enable
with a tuning flag. The current [lock and fencing design](locking-audit-recommendation.md)
remains the limit until the group protocol handles lost replies, partition,
rejoin, simultaneous transfer and retirement, including an old writer with
outstanding device work. Keep the software path sufficient without RDMA,
accelerators, or synchronized wall clocks.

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
